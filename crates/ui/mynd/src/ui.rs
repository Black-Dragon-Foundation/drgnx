//! The builder: a document or presentation function runs once per instance and builds blocks through a [`Ui`]. Only
//! its formulas re-run. `when`, `switch`, `each` and `list` build their children when they come into view and drop them
//! when they leave (in `Documents::sync`, which the frame runs).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use kvardi::Lp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tafl::{
    AnyList, AnyObj, Engine, InstanceKey, List, Model, Obj, Rd, SlabId, Stage, State, StateKey,
    Value,
};

use crate::block::{
    Axis, BlockId, BuildArm, BuildItem, Cut, Flow, InstanceId, Kind, Role, Size, Style, Tree,
};
use crate::present::{Form, Level, Table};
use crate::value::{Icon, Val};

/// The states shared by every instance of a document: one slab per document, and each shared state by (document,
/// name). `Ui::state_shared` is its only writer; a rebuild keeps it.
#[derive(Default)]
pub(crate) struct Shared {
    pub slabs: std::collections::HashMap<Arc<str>, SlabId>,
    pub cells: std::collections::HashMap<(Arc<str>, Arc<str>), Box<dyn std::any::Any>>,
    /// The commands' titles by id (`Documents::set_command_titles`).
    pub titles: std::collections::HashMap<String, String>,
    /// The host's values of the views and of the input (`Documents::set_rules`).
    pub rules: crate::Rules,
}

/// The builder of one instance: its engine, its slab and the block under construction.
pub struct Ui<'a> {
    pub(crate) e: &'a mut Engine,
    pub(crate) tree: &'a mut Tree,
    pub(crate) pres: &'a Table,
    pub(crate) slab: SlabId,
    pub(crate) inst: InstanceId,
    pub(crate) doc: Arc<str>,
    pub(crate) path: Arc<[u32]>,
    pub(crate) parent: BlockId,
    pub(crate) shared: &'a mut Shared,
    /// The documents by name, for [`Ui::embed`].
    pub(crate) docs: &'a std::collections::HashMap<Arc<str>, crate::host::DocFn>,
    /// How many documents embed this one (a document that embeds itself fails at [`MAX_EMBED`]).
    pub(crate) depth: u8,
}

/// How deep documents embed one another.
const MAX_EMBED: u8 = 8;

/// A block just built: its modifiers are set through this.
pub struct BlockRef<'b> {
    tree: &'b mut Tree,
    id: BlockId,
}

/// A row or column.
pub type Track<'b> = BlockRef<'b>;
/// A field.
pub type Field<'b> = BlockRef<'b>;
/// A windowed list.
pub type ListBlock<'b> = BlockRef<'b>;

impl BlockRef<'_> {
    fn mods(&mut self, f: impl FnOnce(&mut crate::block::Mods)) -> &mut Self {
        if let Some(n) = self.tree.get_mut(self.id) {
            f(&mut n.mods);
        }
        self
    }

    /// The block's id (for the host: a list's window, a test's look at what was built).
    pub fn id(&self) -> BlockId {
        self.id
    }
    pub fn width(&mut self, s: impl Into<Size>) -> &mut Self {
        let s = s.into();
        self.mods(|m| m.width = Some(s))
    }
    pub fn height(&mut self, s: impl Into<Size>) -> &mut Self {
        let s = s.into();
        self.mods(|m| m.height = Some(s))
    }
    pub fn style(&mut self, s: Style) -> &mut Self {
        self.mods(|m| m.style = s)
    }
    pub fn role(&mut self, r: Role) -> &mut Self {
        self.mods(|m| m.role = Some(r))
    }
    /// When the track is too narrow, blocks go in this order, lowest first.
    pub fn drop_order(&mut self, n: u32) -> &mut Self {
        self.mods(|m| m.drop_order = Some(n))
    }
    /// A field's hint, shown while it is empty.
    pub fn hint(&mut self, h: &str) -> &mut Self {
        let h = h.to_string();
        self.mods(|m| m.hint = Some(h))
    }

    /// The hint stands at the end of the field, away from the caret.
    pub fn hint_at_end(&mut self) -> &mut Self {
        self.mods(|m| m.hint_end = true)
    }

    /// The block's name for an assistive technology, when its text does not say it.
    pub fn label(&mut self, l: &str) -> &mut Self {
        let l = l.to_string();
        self.mods(|m| m.label = Some(l))
    }
    /// What the block is to its host, which reads it with [`crate::Documents::tag`] and never from what the block shows.
    pub fn tag(&mut self, t: &str) -> &mut Self {
        let t = t.to_string();
        self.mods(|m| m.tag = Some(t))
    }
    pub fn gap(&mut self, g: Lp) -> &mut Self {
        self.mods(|m| m.gap = Some(g))
    }
    /// The block has the focus when its instance opens.
    pub fn focused(&mut self) -> &mut Self {
        self.mods(|m| m.focused = true)
    }
    /// A list shows at most N rows before it scrolls.
    pub fn max_rows(&mut self, n: usize) -> &mut Self {
        self.mods(|m| m.max_rows = Some(n))
    }
    /// Lists of one group share one selection.
    pub fn group(&mut self, g: &str) -> &mut Self {
        let g = g.to_string();
        self.mods(|m| m.group = Some(g))
    }
    /// A track's room around its blocks.
    pub fn pad(&mut self, p: crate::block::Pad) -> &mut Self {
        self.mods(|m| m.pad = Some(p))
    }

    /// The one action of its view (a button): the accent's surface.
    pub fn primary(&mut self) -> &mut Self {
        self.mods(|m| m.primary = true)
    }

    /// The small button of a notice or a strip.
    pub fn small(&mut self) -> &mut Self {
        self.mods(|m| m.small = true)
    }

    /// A button that ends or deletes something for good: the error's surface.
    pub fn danger(&mut self) -> &mut Self {
        self.mods(|m| m.danger = true)
    }

    /// A row that goes on in more lines when it is too narrow for its blocks, with its gap between the lines too. A block
    /// is never narrower than its content while that fits in a line of its own.
    pub fn flow(&mut self) -> &mut Self {
        self.mods(|m| m.flow = Some(Flow::Start))
    }

    /// As [`Self::flow`], with each line at the end edge (the buttons of a dialog).
    pub fn flow_end(&mut self) -> &mut Self {
        self.mods(|m| m.flow = Some(Flow::End))
    }

    /// A list in a column that is as high as its rows; when the column has less room than that, the list has what is left
    /// and scrolls.
    pub fn shrink(&mut self) -> &mut Self {
        self.mods(|m| m.shrink = true)
    }

    /// A list that is given no height is as high as its rows, and at most LP: then it scrolls.
    pub fn max_height(&mut self, lp: f32) -> &mut Self {
        self.mods(|m| m.max_height = Some(lp))
    }

    /// A list that is only read: no row is selected, and the keys and the wheel scroll it.
    pub fn reader(&mut self) -> &mut Self {
        self.mods(|m| m.reader = true)
    }

    /// A list that is longer than its room has a thumb at its end edge: where the part in view is, and how much it is of
    /// the whole.
    pub fn thumb(&mut self) -> &mut Self {
        self.mods(|m| m.thumb = true)
    }

    /// The user can select the words of this text of several looks ([`Ui::rich`]) and of its neighbours in one go: it is
    /// the text with the number PART in its list's row, counted from the top ([`crate::Documents::press_words`]).
    pub fn selectable(&mut self, part: usize) -> &mut Self {
        self.mods(|m| m.part = Some(part))
    }

    /// An icon button with a small number on its upper corner; none for an empty one.
    pub fn badge(&mut self, words: &str) -> &mut Self {
        let words = (!words.is_empty()).then(|| words.to_owned());
        self.mods(|m| m.badge = words)
    }

    /// The text or the icon keeps its colour on a selection too: it stands on a surface of its own.
    /// (A dimmed row leaves it too.)
    pub(crate) fn own_ink(&mut self) -> &mut Self {
        self.mods(|m| m.own_ink = true)
    }

    /// A picture before the words of a button.
    pub fn lead(&mut self, icon: Icon) -> &mut Self {
        self.mods(|m| m.lead = Some(icon))
    }

    /// The key that runs a button too, as a cap after its words. Where the button is cut, the key stays whole.
    pub fn key_hint(&mut self, key: &str) -> &mut Self {
        let key = key.to_owned();
        self.mods(|m| m.keycap = Some(key))
    }

    /// What is typed while the list has the keys goes to the field of its group, and the keys go there too. A blank does
    /// nothing.
    pub fn letters_to_field(&mut self) -> &mut Self {
        self.mods(|m| m.letters_to_field = true)
    }

    pub(crate) fn control(&mut self, control: crate::control::Control) -> &mut Self {
        self.mods(|m| m.control = Some(control))
    }

    /// A button beside the first one: no surface and no ring until the pointer is on it, and muted words.
    pub fn quiet(&mut self) -> &mut Self {
        self.mods(|m| m.quiet = true)
    }

    /// A button that says WORDS in place of its command's title.
    pub fn words(&mut self, words: &str) -> &mut Self {
        if let Some(n) = self.tree.get_mut(self.id)
            && let Kind::Button { label, .. } = &mut n.kind
        {
            *label = words.to_owned();
        }
        self
    }

    /// An icon button that is a dot until the pointer is on it or on what holds it, or the keys are on it (the close
    /// button of a tab whose file is not saved).
    pub fn rest_dot(&mut self) -> &mut Self {
        self.mods(|m| m.rest_dot = true)
    }

    /// An icon button that keeps its room and does not show until the pointer is on it or on what holds it, or the
    /// keys are on it (the close button of a tab that does not show).
    pub fn rest_hidden(&mut self) -> &mut Self {
        self.mods(|m| m.rest_hidden = true)
    }

    /// The block does nothing now: what it holds is drawn disabled and a click runs nothing.
    pub fn disabled(&mut self) -> &mut Self {
        self.mods(|m| m.disabled = true)
    }

    /// Its ink is dimmed: what it holds is there and works, but it is not now.
    pub fn dim(&mut self) -> &mut Self {
        self.mods(|m| m.dim = true)
    }

    /// A second hairline at the bottom of its ring (a key cap).
    pub fn lifted(&mut self) -> &mut Self {
        self.mods(|m| m.lifted = true)
    }

    /// An icon button whose picture has a side of LP (a window's maximise is smaller than its cross).
    pub fn glyph(&mut self, lp: f32) -> &mut Self {
        self.mods(|m| m.glyph = Some(lp))
    }
    /// Draw the block in STATE whatever the pointer and the focus say (a picture of the kit).
    pub fn shows(&mut self, state: crate::kit::State) -> &mut Self {
        self.mods(|m| m.shows = Some(state))
    }
    /// In a stack, the block has its content's size and stands in the middle over the stack's lower edge.
    pub fn foot(&mut self) -> &mut Self {
        self.mods(|m| m.foot = true)
    }
    /// A row centres its blocks on its cross axis.
    pub fn centre(&mut self) -> &mut Self {
        self.mods(|m| m.centre = true)
    }
    /// A text a row may make narrower than its words, so that it ends in an ellipsis.
    pub fn cut(&mut self) -> &mut Self {
        self.mods(|m| m.cut = true)
    }
    /// As [`Self::cut`], but the middle of the text goes and its end stays.
    pub fn cut_middle(&mut self) -> &mut Self {
        self.mods(|m| {
            m.cut = true;
            m.cut_at = Cut::Middle;
        })
    }
    /// As [`Self::cut`], for a path: the end of its folder goes, and its last name stays whole.
    pub fn cut_folder(&mut self) -> &mut Self {
        self.mods(|m| {
            m.cut = true;
            m.cut_at = Cut::Folder;
        })
    }
    /// As [`Self::cut`]; in a row that is too narrow the text has at most SHARE (0 to 1) of the row, before a block goes
    /// and before another text is cut.
    pub fn share(&mut self, share: f32) -> &mut Self {
        self.mods(|m| {
            m.cut = true;
            m.share = Some(share);
        })
    }
    /// A block with no width of its own that is in a row is at most MOST wide, and never wider than the row.
    pub fn at_most(&mut self, most: Lp) -> &mut Self {
        self.mods(|m| m.at_most = Some(most))
    }
    /// Each line of a [`Ui::rich`] text is HIGH: more than its letters need, for words that are read.
    pub fn line_high(&mut self, high: Lp) -> &mut Self {
        self.mods(|m| m.line_high = Some(high))
    }
    /// The first text of this row that may be [`Self::cut`] is cut last, after the ones that follow it.
    pub fn first_kept(&mut self) -> &mut Self {
        self.mods(|m| m.first_kept = true)
    }
    /// The first block of the row, when it is a text, may be [`Self::cut`].
    pub(crate) fn cut_first_text(&mut self) -> &mut Self {
        let first = self.tree.children(self.id).first().copied();
        if let Some(n) = first.and_then(|b| self.tree.get_mut(b))
            && matches!(n.kind, Kind::Text { .. })
        {
            n.mods.cut = true;
        }
        self
    }
    /// The row's first block is a name, the second stands beside it, and the others stand at the end. 60 px between them
    /// stay free in one piece. In a narrow row the blocks with a [`Self::drop_order`] go, and then the name is cut.
    pub fn free_room(&mut self) -> &mut Self {
        self.mods(|m| m.free_room = true)
    }
    /// The row is a strip ([`Ui::strip`]).
    pub(crate) fn as_strip(&mut self) -> &mut Self {
        self.mods(|m| m.strip = true)
    }
    /// What it holds may be out of date: its marks are drawn weaker (the `stale` token).
    pub fn stale(&mut self) -> &mut Self {
        self.mods(|m| m.stale = true)
    }
    /// A text that breaks into lines at its width.
    pub fn wrap(&mut self) -> &mut Self {
        self.mods(|m| m.wrap = true)
    }
    /// The block's surface: a colour token.
    pub fn fill(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.fill = Some(colour))
    }
    /// The block's ring: a colour token (one hairline).
    pub fn ring(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.ring = Some(colour))
    }
    /// The ring is LP wide, not a hairline.
    pub fn ring_width(&mut self, lp: f32) -> &mut Self {
        self.mods(|m| m.ring_width = Some(lp))
    }
    /// A field of a password: it shows a dot for each character, and its text is not copied, not undone, not read by
    /// an agent or a screen reader, and not told to the input method.
    pub fn secret(&mut self) -> &mut Self {
        self.mods(|m| m.secret = true)
    }
    /// The field draws no ring of its own.
    pub fn plain(&mut self) -> &mut Self {
        self.mods(|m| m.plain = true)
    }
    /// The field is the head of its card: no ring of its own, in any theme.
    pub fn head(&mut self) -> &mut Self {
        self.mods(|m| m.head = true)
    }
    /// The field has larger letters and a stronger caret: it is what its card is for.
    pub fn large(&mut self) -> &mut Self {
        self.mods(|m| m.large = true)
    }
    /// The block keeps its room and shows nothing.
    pub fn unseen(&mut self) -> &mut Self {
        self.mods(|m| m.unseen = true)
    }
    /// The block lies over others and takes no pointer: a press and a drop reach what is under it.
    pub fn through(&mut self) -> &mut Self {
        self.mods(|m| m.through = true)
    }
    /// The block's ring takes the focus colour while the focus is in it, with a soft line outside it.
    pub fn focus_within(&mut self) -> &mut Self {
        self.mods(|m| m.focus_within = true)
    }
    /// The block takes the window's focus at the first frame where the window has none: the first action of a page.
    pub fn autofocus(&mut self) -> &mut Self {
        self.mods(|m| m.autofocus = true)
    }
    /// A ring in the block's own colour, only where the theme has rings of that kind (`rings = "current"`).
    pub fn ring_current(&mut self) -> &mut Self {
        self.mods(|m| m.ring_current = true)
    }
    /// The block's surface where the theme has rings of that kind: there a tint is no colour.
    pub fn fill_current(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.fill_current = Some(colour))
    }
    /// The corner radius of the block's surface and ring: a metric token.
    pub fn round(&mut self, radius: mot::Token) -> &mut Self {
        self.mods(|m| m.round = Some(radius))
    }
    /// The radius (logical px) of the upper corners of the block's surface and ring; the lower edge is square.
    pub fn round_top(&mut self, lp: f32) -> &mut Self {
        self.mods(|m| m.round_top = Some(lp))
    }
    /// A line 2 px high on the upper edge, 10 px in from each side: the look's sign of the current place (the tab of the
    /// group worked in last).
    pub fn mark_top(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.mark_top = Some(colour))
    }
    /// A line 2 px wide along the left edge, that follows the round corners of a chosen row: the look's sign of the group
    /// whose rows show.
    pub fn mark_left(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.mark_left = Some(colour))
    }
    /// A hairline along the lower edge, under the block's children.
    pub fn rule_below(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.rule_below = Some(colour))
    }
    /// The surface goes from its `fill` at the left to COLOUR at the right.
    pub fn gradient(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.gradient = Some(colour))
    }
    /// A line through a text.
    pub fn struck(&mut self) -> &mut Self {
        self.mods(|m| m.struck = true)
    }
    /// Only the user can read the block and what it holds: the agent API leaves it out.
    pub fn user_only(&mut self) -> &mut Self {
        self.mods(|m| m.user_only = true)
    }
    /// The parts of a text that a search found, as bytes from and to. The text must be on one line; one whose words
    /// change is in a [`Ui::switch`] on them.
    pub fn marks(&mut self, marks: &[(usize, usize)]) -> &mut Self {
        let marks = marks.to_vec();
        self.mods(|m| m.marks = marks)
    }
    /// The found parts ([`BlockRef::marks`]) are letters in the accent's colour, with no box. High contrast keeps its line
    /// under them.
    pub fn marks_ink(&mut self) -> &mut Self {
        self.mods(|m| m.marks_ink = true)
    }
    /// The text says why the block around it is disabled: it stays readable there.
    pub fn why(&mut self) -> &mut Self {
        self.mods(|m| m.why = true)
    }
    /// The colour of a text or an icon.
    pub fn colour(&mut self, colour: mot::Token) -> &mut Self {
        self.mods(|m| m.colour = Some(colour))
    }
    /// On a selection's surface the text or the icon has the colour of the text, not its own.
    pub fn strong_selected(&mut self) -> &mut Self {
        self.mods(|m| m.strong_selected = true)
    }
    /// A button with no surface of its own.
    pub fn flat(&mut self) -> &mut Self {
        self.mods(|m| m.flat = true)
    }
    /// The block is PART of a drop-down or of a number field.
    pub(crate) fn part_of(&mut self, part: crate::chooser::Part) -> &mut Self {
        self.mods(|m| m.part_of = Some(part))
    }
    /// The block is the popup of its stack, ANCHOR below its top.
    pub(crate) fn popup(&mut self, anchor: f32) -> &mut Self {
        self.mods(|m| m.popup = Some(anchor))
    }
    /// A click on the block, or on what it holds, runs CMD on ARG (as a button does).
    pub fn press(&mut self, cmd: &str, arg: Option<AnyObj>) -> &mut Self {
        let cmd = bod::CommandId::from(cmd);
        self.mods(|m| m.press = Some((cmd, arg)))
    }
}

fn hash_of<K: Hash>(k: &K) -> u64 {
    let mut h = DefaultHasher::new();
    k.hash(&mut h);
    h.finish()
}

impl<'a> Ui<'a> {
    fn add(&mut self, kind: Kind) -> BlockRef<'_> {
        let id = self.tree.add(self.inst, Some(self.parent), kind);
        BlockRef {
            tree: self.tree,
            id,
        }
    }

    /// Build F's blocks under block B.
    pub(crate) fn under<R>(&mut self, b: BlockId, f: impl FnOnce(&mut Ui) -> R) -> R {
        let old = std::mem::replace(&mut self.parent, b);
        let r = f(self);
        self.parent = old;
        r
    }

    /// Block ID, built before, for its modifiers.
    pub(crate) fn block(&mut self, id: BlockId) -> BlockRef<'_> {
        BlockRef {
            tree: self.tree,
            id,
        }
    }

    fn formula<T: Value>(&mut self, f: impl Fn(&Rd) -> T + 'static) -> Val<T> {
        Val::Cell(self.e.formula(self.slab, Stage::Formula, f))
    }

    /// A state of this instance found by NAME: it survives the instance being dropped and made again (a list item
    /// scrolled out and back, a live reload).
    pub fn state<T: Value + Serialize + DeserializeOwned>(
        &mut self,
        name: &str,
        init: T,
    ) -> State<T> {
        let k = StateKey {
            doc: self.doc.clone(),
            path: self.path.clone(),
            name: Arc::from(name),
        };
        self.e.named_state(self.slab, k, init)
    }

    /// A state found by NAME that every instance of this document shares (it lives with the documents, not with one
    /// instance): two Explorers with a shared filter show the same filter.
    pub fn state_shared<T: Value + Serialize + DeserializeOwned>(
        &mut self,
        name: &str,
        init: T,
    ) -> State<T> {
        let key = (self.doc.clone(), Arc::<str>::from(name));
        if let Some(s) = self
            .shared
            .cells
            .get(&key)
            .and_then(|b| b.downcast_ref::<State<T>>())
        {
            return *s;
        }
        let doc = self.doc.clone();
        let e = &mut *self.e;
        let slab = *self.shared.slabs.entry(doc.clone()).or_insert_with(|| {
            e.slab(InstanceKey {
                doc: doc.clone(),
                path: Arc::from(&[][..]),
            })
        });
        let k = StateKey {
            doc,
            path: Arc::from(&[][..]),
            name: key.1.clone(),
        };
        let s = self.e.named_state(slab, k, init);
        self.shared.cells.insert(key, Box::new(s));
        s
    }

    /// The items of L for which F holds, in order (an incremental filter).
    pub fn filter<T: Model>(
        &mut self,
        l: List<T>,
        f: impl Fn(Obj<T>, &Rd) -> bool + 'static,
    ) -> List<T> {
        l.filter(self.e, f)
    }

    /// Text that F computes.
    pub fn text(&mut self, f: impl Fn(&Rd) -> String + 'static) -> BlockRef<'_> {
        let v = self.formula(f);
        self.add(Kind::Text { v, heading: false })
    }

    /// Static text.
    pub fn label(&mut self, s: &str) -> BlockRef<'_> {
        self.add(Kind::Text {
            v: Val::Static(s.to_string()),
            heading: false,
        })
    }

    /// Static words of several looks, in lines that break at its width: RUNS in their order, each with its look. A newline
    /// starts a line.
    pub fn rich(&mut self, runs: &[(crate::Ink, String)]) -> BlockRef<'_> {
        let words: String = runs.iter().map(|(_, words)| words.as_str()).collect();
        let mut b = self.label(&words);
        b.mods(|m| m.rich = Some(runs.into()));
        b
    }

    /// A grid of monospace cells: a terminal's screen. The caller gives it its size. No agent reads what it shows.
    /// NAME is the block's words, which are not drawn: how the caller finds the grid's place in a frame.
    pub fn cells(&mut self, name: &str, cells: std::rc::Rc<crate::cells::Cells>) -> BlockRef<'_> {
        let mut b = self.label(name);
        b.mods(|m| {
            m.cells = Some(cells);
            m.user_only = true;
        });
        b
    }

    /// A key as its cap (the look's `kbd`/`.k`: the key's name in subtle caption text, one line in `border-strong` around it
    /// that is two px thick below, the chip radius, 5 logical px of room inside the line).
    pub fn keycap(&mut self, key: &str) -> BlockRef<'_> {
        let key = key.to_string();
        self.keycap_of(move |_| key.clone())
    }

    /// A key as its cap, with the key's name that F computes (a row's chord, which a rebind changes).
    pub fn keycap_of(&mut self, f: impl Fn(&Rd) -> String + 'static) -> BlockRef<'_> {
        self.keycap_in(mot::Token::Subtle, f)
    }

    /// A key as its cap, with its name in COLOUR.
    pub(crate) fn keycap_in(
        &mut self,
        colour: mot::Token,
        f: impl Fn(&Rd) -> String + 'static,
    ) -> BlockRef<'_> {
        let mut b = self.row(move |ui| {
            ui.text(f)
                .style(Style::Subtle)
                .colour(colour)
                .strong_selected();
        });
        b.pad(crate::block::Pad::xy(crate::kit::size::KEY_PAD, 0.0))
            .height(Lp(crate::kit::size::KEY))
            .centre()
            .ring(mot::Token::BorderStrong)
            .round(mot::Token::RChip)
            .lifted();
        b
    }

    pub fn heading(&mut self, f: impl Fn(&Rd) -> String + 'static) -> BlockRef<'_> {
        let v = self.formula(f);
        let mut b = self.add(Kind::Text { v, heading: true });
        b.style(Style::Heading);
        b
    }

    /// A decoded picture. Its width is its place's at most; the host reads which pictures a frame drew
    /// ([`crate::Documents::pictures_drawn`]).
    pub fn picture(&mut self, f: impl Fn(&Rd) -> crate::picture::Shown + 'static) -> BlockRef<'_> {
        let v = self.formula(f);
        self.add(Kind::Picture(v))
    }

    pub fn icon(&mut self, f: impl Fn(&Rd) -> Icon + 'static) -> BlockRef<'_> {
        let v = self.formula(f);
        self.add(Kind::Icon(v))
    }

    /// An icon that runs CMD; LABEL is its name (a tooltip and an assistive technology read it).
    pub fn icon_button(&mut self, icon: Icon, label: &str, cmd: &str) -> BlockRef<'_> {
        self.icon_button_any(icon, label, cmd, None)
    }

    /// An icon that runs CMD on ARG, whose type is known by name only (Luau's).
    pub(crate) fn icon_button_any(
        &mut self,
        icon: Icon,
        label: &str,
        cmd: &str,
        arg: Option<AnyObj>,
    ) -> BlockRef<'_> {
        self.add(Kind::Button {
            cmd: bod::CommandId::from(cmd),
            arg,
            label: label.to_string(),
            icon: Some(icon),
        })
    }

    /// A button that runs CMD with ARG; its text is the command's title (the host's registry) or its id.
    pub fn button<T: Model>(&mut self, cmd: &str, arg: Obj<T>) -> BlockRef<'_> {
        self.button_any(cmd, Some(arg.erase()))
    }

    /// A button that runs CMD with ARG, whose type is known by name only (Luau's).
    pub fn button_any(&mut self, cmd: &str, arg: Option<AnyObj>) -> BlockRef<'_> {
        let label = self
            .shared
            .titles
            .get(cmd)
            .cloned()
            .unwrap_or_else(|| cmd.to_string());
        self.add(Kind::Button {
            cmd: bod::CommandId::from(cmd),
            arg,
            label,
            icon: None,
        })
    }

    /// A field that edits S.
    pub fn input(&mut self, s: State<String>) -> BlockRef<'_> {
        self.add(Kind::Input { state: s })
    }

    pub(crate) fn track(&mut self, kind: Kind, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let id = self.tree.add(self.inst, Some(self.parent), kind);
        self.under(id, f);
        BlockRef {
            tree: self.tree,
            id,
        }
    }

    pub fn row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.track(Kind::Track(Axis::Row), f)
    }

    pub fn column(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.track(Kind::Track(Axis::Column), f)
    }

    /// A column whose blocks can be other ones in a narrow or a low place: F gets a state with how many of WIDTHS and of
    /// HEIGHTS (logical px) the column has reached. The layout writes it before the frame is drawn, so no frame shows the
    /// blocks of another size.
    pub fn room(
        &mut self,
        widths: &[f32],
        heights: &[f32],
        f: impl FnOnce(&mut Ui, State<(usize, usize)>),
    ) -> BlockRef<'_> {
        let now = self.e.state(self.slab, (widths.len(), heights.len()));
        let steps = crate::block::RoomSteps {
            widths: widths.to_vec(),
            heights: heights.to_vec(),
            now,
        };
        let mut b = self.column(|ui| f(ui, now));
        b.mods(|m| m.room = Some(Rc::new(steps)));
        b
    }

    pub fn card(&mut self, level: Level, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        self.track(Kind::Card(level), f)
    }

    /// The blocks of the document NAME, built here: it is the host of another document (a dock or a pane shows a view).
    /// Its cells and named states are this document's, at this place in its tree. A name no document has, or documents
    /// that embed one another more than eight deep, is an error.
    pub fn embed(&mut self, name: &str) -> villa::Result<()> {
        self.embed_with(name, &crate::host::Args::new())
    }

    /// [`Ui::embed`] with ARGS: the embedded document's arguments, as `Documents::open` gives them (a view over a model
    /// that its host holds). An argument of the wrong type is the embedded document's own error.
    pub fn embed_with(&mut self, name: &str, args: &crate::host::Args) -> villa::Result<()> {
        let f = self.docs.get(name).cloned().ok_or_else(|| {
            villa::Error::not_found(format!("There is no document `{name}` to embed."))
        })?;
        if self.depth >= MAX_EMBED {
            return Err(villa::Error::invalid(format!(
                "The document `{name}` is embedded more than {MAX_EMBED} deep: a document embeds itself."
            )));
        }
        self.depth += 1;
        let built = f(self, args);
        self.depth -= 1;
        built
    }

    /// Room that takes what its track has left.
    pub fn spacer(&mut self) {
        self.add(Kind::Spacer);
    }

    /// F's blocks while COND holds; built when it becomes true, dropped when it becomes false.
    pub fn when(&mut self, cond: impl Fn(&Rd) -> bool + 'static, f: impl Fn(&mut Ui) + 'static) {
        self.when_block(cond, f);
    }

    /// [`Ui::when`], and the block that F's blocks stand in: a track asks that one where it stands.
    pub(crate) fn when_block(
        &mut self,
        cond: impl Fn(&Rd) -> bool + 'static,
        f: impl Fn(&mut Ui) + 'static,
    ) -> BlockRef<'_> {
        let key = self
            .e
            .formula(self.slab, Stage::Structure, move |r| u64::from(cond(r)));
        let build: BuildArm = Rc::new(move |ui, k| {
            if k != 0 {
                f(ui);
            }
        });
        self.add(Kind::Branch {
            key,
            build,
            shown: None,
            slab: None,
        })
    }

    /// The arm for V's value: built again when the value changes.
    pub fn switch<K: Value + Hash>(
        &mut self,
        v: impl Fn(&Rd) -> K + 'static,
        arms: impl Fn(&mut Ui, &K) + 'static,
    ) {
        let typed = self.e.formula(self.slab, Stage::Structure, v);
        let key = self
            .e
            .formula(self.slab, Stage::Structure, move |r| hash_of(&typed.get(r)));
        let build: BuildArm = Rc::new(move |ui, _| {
            let k = ui.e.pull(typed);
            arms(ui, &k);
        });
        self.add(Kind::Branch {
            key,
            build,
            shown: None,
            slab: None,
        });
    }

    fn each_of<T: Model>(
        &mut self,
        l: List<T>,
        windowed: bool,
        f: impl Fn(&mut Ui, Obj<T>) + 'static,
    ) -> BlockRef<'_> {
        self.each_any(l.erase(), windowed, move |ui, o| {
            if let Some(it) = o.downcast::<T>() {
                f(ui, it);
            }
        })
    }

    /// `each` and `list` over a collection whose item type is known by name only (Luau's).
    pub(crate) fn each_any(
        &mut self,
        l: AnyList,
        windowed: bool,
        f: impl Fn(&mut Ui, AnyObj) + 'static,
    ) -> BlockRef<'_> {
        let view = self.e.state(self.slab, (0usize, 0usize));
        let rows = self.e.formula(self.slab, Stage::Structure, move |r| {
            let range = if windowed {
                let (first, count) = view.get(r);
                // one screen of overscan below, and above when there is room
                first.saturating_sub(count)..first + 2 * count
            } else {
                0..l.len(r)
            };
            l.window(r, range)
        });
        let build: BuildItem = Rc::new(f);
        self.add(Kind::Each {
            list: l,
            build,
            windowed,
            view,
            rows,
            items: Vec::new(),
        })
    }

    /// F's blocks for every item of L.
    pub fn each<T: Model>(
        &mut self,
        l: List<T>,
        f: impl Fn(&mut Ui, Obj<T>) + 'static,
    ) -> BlockRef<'_> {
        self.each_of(l, false, f)
    }

    /// A windowed, navigable list: F's blocks for the items in view (and one screen of overscan).
    pub fn list<T: Model>(
        &mut self,
        l: List<T>,
        f: impl Fn(&mut Ui, Obj<T>) + 'static,
    ) -> BlockRef<'_> {
        self.each_of(l, true, f)
    }

    /// The list L as [`Ui::list`] makes it, and the state that says how many lines of it, each LINE high, are below its
    /// view, and whether it is higher than its view.
    pub(crate) fn list_with_rest<T: Model>(
        &mut self,
        l: List<T>,
        line: f32,
        f: impl Fn(&mut Ui, Obj<T>) + 'static,
    ) -> (BlockRef<'_>, State<(usize, bool)>) {
        let now = self.e.state(self.slab, (0, false));
        let mut b = self.list(l, f);
        let line = Some(line);
        b.mods(|m| m.rest = Some(crate::block::Rest { line, now }));
        (b, now)
    }

    /// The list L as [`Ui::list`] makes it, for a talk: it is only read, and it stands on its end while more comes, until
    /// the user scrolls it away. The state says how many rows are below its view, and whether it is away from its end.
    pub fn talk_list<T: Model>(
        &mut self,
        l: List<T>,
        f: impl Fn(&mut Ui, Obj<T>) + 'static,
    ) -> (BlockRef<'_>, State<(usize, bool)>) {
        let now = self.e.state(self.slab, (0, false));
        let mut b = self.list(l, f);
        b.mods(|m| {
            m.rest = Some(crate::block::Rest { line: None, now });
            m.follow = true;
            m.reader = true;
        });
        (b, now)
    }

    /// The row of a list's item that has more than its row (a heading over the first of a group): a kit's `list_row` that
    /// the list's selection is drawn on. A click beside it selects nothing, and Tab stops at the list, never at the row. An
    /// assistive technology calls the item what SAYS computes.
    pub fn item_row(
        &mut self,
        says: impl Fn(&Rd) -> String + 'static,
        f: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let says = self.formula(says);
        let mut b = self.list_row(f);
        b.mods(|m| m.item_row = Some(says));
        b
    }

    /// IT in its type's presentation.
    pub fn show<T: Model>(&mut self, it: Obj<T>) -> BlockRef<'_> {
        self.show_as(it, Form::Default)
    }

    /// IT in its type's presentation, in form F.
    pub fn show_as<T: Model>(&mut self, it: Obj<T>, f: Form) -> BlockRef<'_> {
        self.show_any(it.erase(), f)
    }

    /// OBJ, whose type is known by name only (Luau's), in its type's presentation in form F.
    pub(crate) fn show_any(&mut self, obj: AnyObj, f: Form) -> BlockRef<'_> {
        let id = self.tree.add(
            self.inst,
            Some(self.parent),
            Kind::Show {
                obj,
                form: f,
                slab: None,
            },
        );
        if let Some(entry) = self.pres.by_type.get(obj.ty()).cloned() {
            let key = tafl::InstanceKey {
                doc: self.doc.clone(),
                path: self.path.clone(),
            };
            let slab = self.e.slab(key);
            if let Some(Kind::Show { slab: s, .. }) = self.tree.get_mut(id).map(|n| &mut n.kind) {
                *s = Some(slab);
            }
            let old = std::mem::replace(&mut self.slab, slab);
            self.under(id, |ui| (entry.form)(ui, obj, f));
            self.slab = old;
        }
        BlockRef {
            tree: self.tree,
            id,
        }
    }
}
