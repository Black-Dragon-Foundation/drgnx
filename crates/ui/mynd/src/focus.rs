//! Focus: one focused block per window. The tab order is document order over the focusable blocks (fields, buttons,
//! lists, presentations with a default command) that the last frame placed; the focus ring is a decoration of the
//! focused block.

use std::cell::Cell;
use std::rc::Rc;

use tafl::Obj;

use crate::block::{BlockId, BlockName, InstanceId, Kind};
use crate::host::Documents;
use crate::input::{Focus, KeysMark, Overlay, Wanted};
use crate::view::ViewModel;

/// What [`Documents::refocus`] compares.
#[derive(PartialEq)]
pub(crate) struct Same {
    kind: &'static str,
    press: Option<bod::CommandId>,
    obj: Option<tafl::Key>,
    name: Option<String>,
}

impl Documents {
    /// Window WINDOW's focused block.
    pub fn focus(&self, window: u64) -> Option<BlockName> {
        self.focused(window).and_then(|b| self.key_of(b))
    }

    /// The focused block's id (none when the block is gone).
    pub fn focused(&self, window: u64) -> Option<BlockId> {
        self.inp
            .focus
            .get(&window)
            .map(|f| f.block)
            .filter(|b| self.tree.get(*b).is_some())
    }

    /// The command Enter runs in window WINDOW: the focused block's button or `press`, with its object. The app runs it (a
    /// `bod` command is the app's), as it runs a click's. A list's selected row runs its type's default command inside
    /// [`Documents::key`]. A disabled block, or one under a disabled one, runs nothing, as under a click.
    pub fn focus_press(&self, window: u64) -> Option<(bod::CommandId, Option<tafl::AnyObj>)> {
        let b = self.focused(window)?;
        let blocks = self.hit_of(b).blocks;
        if blocks
            .iter()
            .any(|x| self.tree.get(*x).is_some_and(|n| n.mods.disabled))
        {
            return None;
        }
        self.press_of(&blocks)
    }

    /// The command of the innermost button or `press` among BLOCKS (innermost first), with its object.
    pub fn press_of(&self, blocks: &[BlockId]) -> Option<(bod::CommandId, Option<tafl::AnyObj>)> {
        blocks.iter().find_map(|x| {
            let n = self.tree.get(*x)?;
            match &n.kind {
                Kind::Button { cmd, arg, .. } => Some((cmd.clone(), *arg)),
                _ => n.mods.press.clone(),
            }
        })
    }

    /// What makes a block built again the same one as block B: what it runs and for which object.
    pub(crate) fn sameness(&self, b: BlockId) -> Option<Same> {
        let n = self.tree.get(b)?;
        let press = match &n.kind {
            Kind::Button { cmd, arg, .. } => Some((cmd.clone(), *arg)),
            _ => n.mods.press.clone(),
        };
        let mut at = Some(b);
        let mut item = None;
        while let Some(x) = at.and_then(|x| self.tree.get(x)) {
            if let Kind::Item { obj, .. } | Kind::Show { obj, .. } = x.kind {
                item = Some(obj.key());
                break;
            }
            at = x.parent;
        }
        // a text view is the document and the tab it shows: two texts are never the same block
        let view = match &n.kind {
            Kind::View(v) => Some(match v.src {
                crate::view::Source::View(o) => o.key(),
                crate::view::Source::Excerpts(o) => o.key(),
            }),
            _ => None,
        };
        let obj = view
            .or_else(|| press.as_ref().and_then(|(_, arg)| arg.map(|a| a.key())))
            .or(item);
        // a block that runs nothing and stands for no object is known by its name
        let name = (press.is_none() && obj.is_none())
            .then(|| n.mods.label.clone())
            .flatten();
        Some(Same {
            kind: n.kind.name(),
            press: press.map(|(cmd, _)| cmd),
            obj,
            name,
        })
    }

    /// Where `autofocus` block X puts the focus: the first block in it (X too) that does something with Enter, and the
    /// block that only shows an object (`show`) when nothing inside it does.
    fn landing(&self, x: BlockId) -> Option<BlockId> {
        let under = self.tree.subtree(x);
        let first = |show: bool| {
            under.iter().copied().find(|y| {
                let shows = matches!(self.tree.get(*y).map(|n| &n.kind), Some(Kind::Show { .. }));
                self.focusable(*y) && (show || !shows)
            })
        };
        first(false).or_else(|| first(true))
    }

    /// Where the first `autofocus` block among BLOCKS puts the focus.
    pub(crate) fn asking(&self, blocks: impl IntoIterator<Item = BlockId>) -> Option<BlockId> {
        blocks
            .into_iter()
            .filter(|x| self.tree.get(*x).is_some_and(|n| n.mods.autofocus))
            .find_map(|x| self.landing(x))
    }

    /// Whether an `autofocus` block puts the focus on B.
    pub(crate) fn asks_for(&self, b: BlockId) -> bool {
        let mut at = Some(b);
        while let Some((x, n)) = at.and_then(|x| Some((x, self.tree.get(x)?))) {
            if n.mods.autofocus && self.landing(x) == Some(b) {
                return true;
            }
            at = n.parent;
        }
        false
    }

    /// The user chose block B in window WINDOW: it has the focus, and `autofocus` does not move it.
    pub(crate) fn choose_block(&mut self, window: u64, block: BlockId) {
        let given = false;
        self.inp.focus.insert(window, Focus { block, given });
        self.inp.wanted.remove(&window);
    }

    /// The user acted on what has the focus of window WINDOW: it is chosen now.
    pub(crate) fn choose(&mut self, window: u64) {
        let tree = &self.tree;
        if let Some(f) = self.inp.focus.get_mut(&window)
            && tree.get(f.block).is_some()
        {
            f.given = false;
        }
    }

    /// Window WINDOW's focus was in the arm that branch B built before, on a block that was SAME. A chosen one (GIVEN
    /// false) goes (1) to the one new block that is the same, else (2) to where an `autofocus` block of the new arm puts
    /// it, as a given focus, else nowhere: no other block takes it, so an Enter or a typed letter that was meant for one
    /// thing never does another one. A given one looks in the new arm first: it stays on the same block while an
    /// `autofocus` block puts it there, else it goes where one of the new arm puts it; with none there, the frame looks in
    /// the whole window.
    pub(crate) fn refocus(&mut self, window: u64, b: BlockId, same: &Same, given: bool) {
        if self.focused(window).is_some() {
            return;
        }
        if let Some(f) = self.again(b, same, given) {
            self.inp.focus.insert(window, f);
        }
    }

    /// [`Documents::refocus`] for the focus that the overlay DEPTH over window WINDOW holds back: it comes back to what
    /// the new arm has for it when the overlay closes.
    pub(crate) fn refocus_back(
        &mut self,
        window: u64,
        depth: usize,
        b: BlockId,
        same: &Same,
        given: bool,
    ) {
        let next = self.again(b, same, given);
        let tree = &self.tree;
        let over = self.inp.overlay.get_mut(&window);
        if let Some(o) = over.and_then(|all| all.get_mut(depth))
            && o.back.is_some_and(|f| tree.get(f.block).is_none())
            && next.is_some()
        {
            o.back = next;
        }
    }

    /// The focus that the new arm of branch B has for one that was on a block that was SAME ([`Documents::refocus`]).
    fn again(&self, b: BlockId, same: &Same, given: bool) -> Option<Focus> {
        let under = self.tree.subtree(b);
        let mut alike = under
            .iter()
            .copied()
            .filter(|x| self.focusable(*x) && self.sameness(*x).as_ref() == Some(same));
        let one = match (alike.next(), alike.next()) {
            (Some(block), None) => Some(block),
            _ => None,
        };
        match one.filter(|x| !given || self.asks_for(*x)) {
            Some(block) => Some(Focus { block, given }),
            None => self
                .asking(under.iter().copied())
                .map(|block| Focus { block, given: true }),
        }
    }

    /// The frame of window WINDOW that was built last is on the screen.
    pub fn shown(&mut self, window: u64) {
        match self.inp.drawn.get(&window) {
            Some(&block) => self.inp.seen.insert(window, block),
            None => self.inp.seen.remove(&window),
        };
    }

    /// Whether window WINDOW's focus was given to a block that no frame on the screen shows with it: Enter does not act
    /// on it yet.
    pub fn focus_unseen(&self, window: u64) -> bool {
        self.inp.focus.get(&window).is_some_and(|f| {
            f.given
                && self.tree.get(f.block).is_some()
                && self.inp.seen.get(&window) != Some(&f.block)
        })
    }

    /// Where window WINDOW's keys are, by the user: what [`Documents::keys_stayed`] compares with.
    pub fn keys_mark(&self, window: u64) -> KeysMark {
        KeysMark {
            chosen: self.chosen(window),
            wanted: self.inp.wanted.get(&window).cloned(),
        }
    }

    /// Whether window WINDOW's keys are where they were at MARK, or nowhere that the user put them. A given focus moves by
    /// itself, so it is no place of the user's.
    pub fn keys_stayed(&self, window: u64, mark: &KeysMark) -> bool {
        let chosen = self.chosen(window);
        let same = match self.inp.wanted.get(&window) {
            None => true,
            Some(w) => mark.wanted.as_ref().is_some_and(|m| m.is(w)),
        };
        same && (chosen.is_none() || chosen == mark.chosen)
    }

    /// What the user chose in window WINDOW, as a block built again would be the same one.
    fn chosen(&self, window: u64) -> Option<Same> {
        let f = self.inp.focus.get(&window).filter(|f| !f.given)?;
        self.sameness(f.block)
    }

    /// Window WINDOW's focus goes to the block of the view that VIEW holds, at the first frame in which that block is
    /// there (VIEW may still be empty: a file that is read). Until then the window's focus is nowhere. A command that takes
    /// the focused part away says so with this where the keys go.
    pub fn focus_view(&mut self, window: u64, view: Rc<Cell<Option<Obj<ViewModel>>>>) {
        self.inp.focus.remove(&window);
        self.inp.wanted.insert(window, Wanted::View(view));
    }

    /// Window WINDOW's focus goes to the field of group GROUP, at the first frame in which that field is there, as
    /// [`Documents::focus_view`] does for a view.
    pub fn focus_field(&mut self, window: u64, group: &str) {
        self.inp.focus.remove(&window);
        self.inp
            .wanted
            .insert(window, Wanted::Field(group.to_owned()));
    }

    /// The field of group GROUP takes window WINDOW's focus now, without the wait for a frame; false when it is not there.
    pub fn focus_field_now(&mut self, window: u64, group: &str) -> bool {
        let shown = self.instances.iter().flatten();
        let shown = shown.filter(|x| x.at.window == window);
        let field = shown.flat_map(|x| self.tree.subtree(x.root)).find(|b| {
            self.tree.get(*b).is_some_and(|n| {
                matches!(n.kind, Kind::Input { .. }) && n.mods.group.as_deref() == Some(group)
            })
        });
        field.is_some_and(|b| self.set_focus(window, b))
    }

    /// Window WINDOW's focus goes to the list of group GROUP, at the first frame in which that list is there (a dock
    /// that was hidden builds it then).
    pub fn want_list(&mut self, window: u64, group: &str) {
        self.inp.focus.remove(&window);
        self.inp
            .wanted
            .insert(window, Wanted::List(group.to_owned()));
    }

    /// The view that window WINDOW's focus waits for ([`Documents::focus_view`]).
    pub fn wanted_view(&self, window: u64) -> Option<&Rc<Cell<Option<Obj<ViewModel>>>>> {
        match self.inp.wanted.get(&window)? {
            Wanted::View(view) => Some(view),
            Wanted::Field(_) | Wanted::List(_) => None,
        }
    }

    /// Window WINDOW has no focus now (a document that opens on top says its own autofocus block takes it).
    pub fn clear_focus(&mut self, window: u64) {
        self.inp.focus.remove(&window);
        self.inp.wanted.remove(&window);
    }

    /// Instance I is the topmost overlay over window WINDOW: the pointer and Tab stay inside it, and the focus it takes
    /// comes back when it closes ([`Documents::close`]). One that is open already stays open under it.
    pub fn open_overlay(&mut self, window: u64, i: InstanceId) {
        // a focus that is nowhere comes back as that too: no `autofocus` takes it after the overlay
        let back = self.inp.focus.remove(&window);
        self.inp.hover.remove(&window);
        let over = self.inp.overlay.entry(window).or_default();
        over.push(Overlay {
            instance: i,
            back,
            list: false,
        });
    }

    /// [`Documents::open_overlay`] of a list beside the typing (completions, places): the focus stays, so what the user
    /// types still goes to the text.
    pub fn open_list_overlay(&mut self, window: u64, i: InstanceId) {
        let back = self.inp.focus.get(&window).copied();
        self.inp.hover.remove(&window);
        let over = self.inp.overlay.entry(window).or_default();
        over.push(Overlay {
            instance: i,
            back,
            list: true,
        });
    }

    /// The topmost overlay over window WINDOW.
    pub(crate) fn top_overlay(&self, window: u64) -> Option<InstanceId> {
        Some(self.inp.overlay.get(&window)?.last()?.instance)
    }

    /// Whether an overlay is open over window WINDOW.
    pub(crate) fn has_overlay(&self, window: u64) -> bool {
        self.key_overlay(window).is_some()
    }

    /// The topmost overlay over window WINDOW when it has taken the keys (a list beside the typing has not).
    pub(crate) fn key_overlay(&self, window: u64) -> Option<InstanceId> {
        let top = self.inp.overlay.get(&window)?.last()?;
        (!top.list).then_some(top.instance)
    }

    /// Instance I closes: when it was an overlay, the focus it took comes back. The one over it, when there is one, keeps
    /// the keys and gives that focus back at its own end.
    pub(crate) fn end_overlay(&mut self, i: InstanceId) {
        let mut all = self.inp.overlay.iter_mut();
        let found = all.find_map(|(w, over)| {
            let at = over.iter().position(|o| o.instance == i)?;
            let o = over.remove(at);
            match over.get_mut(at) {
                Some(above) => {
                    above.back = o.back;
                    None
                }
                None => Some((*w, o)),
            }
        });
        self.inp.overlay.retain(|_, over| !over.is_empty());
        let Some((window, o)) = found else {
            return;
        };
        // a list took no focus: one that lies outside it stays where it is now
        let outside = |b: BlockId| self.tree.get(b).is_some_and(|n| n.key.instance != i);
        if o.list && self.focused(window).is_some_and(outside) {
            return;
        }
        match o
            .back
            .filter(|f| !f.given || self.tree.get(f.block).is_some())
        {
            Some(f) => self.inp.focus.insert(window, f),
            None => self.inp.focus.remove(&window),
        };
    }

    /// Whether instance I is one the window WINDOW's pointer and Tab reach: any, or the topmost overlay only.
    pub(crate) fn reaches(&self, window: u64, i: usize) -> bool {
        self.top_overlay(window)
            .is_none_or(|top| top.0 as usize == i)
    }

    /// Whether the keys of window WINDOW can go to block B ([`Documents::reaches`]).
    pub(crate) fn is_reached(&self, window: u64, b: BlockId) -> bool {
        let of = self.tree.get(b).map(|n| n.key.instance.0 as usize);
        of.is_some_and(|i| self.reaches(window, i))
    }

    /// Whether window WINDOW's focus is a text field: a typed character is its text, whatever else the character would do.
    pub fn text_focused(&self, window: u64) -> bool {
        self.focused(window)
            .and_then(|b| self.tree.get(b))
            .is_some_and(|n| matches!(n.kind, Kind::Input { .. }))
    }

    /// Focus block B in window WINDOW (a block that cannot take the focus is refused).
    pub fn set_focus(&mut self, window: u64, b: BlockId) -> bool {
        if !self.focusable(b) {
            return false;
        }
        self.choose_block(window, b);
        true
    }

    /// Window WINDOW's focus goes to the first block that takes one in what shows OBJ there; false when nothing does.
    pub fn focus_shown(&mut self, window: u64, obj: tafl::AnyObj) -> bool {
        let block = {
            let of = |b: &BlockId| match self.tree.get(*b).map(|n| &n.kind) {
                Some(Kind::Show { obj: o, .. }) => *o == obj,
                _ => false,
            };
            let seen = |b: &BlockId| self.lay.placed.contains_key(b);
            let blocks = self
                .instances
                .iter()
                .flatten()
                .filter(|x| x.at.window == window)
                .flat_map(|x| self.tree.subtree(x.root));
            blocks
                .filter(of)
                .flat_map(|b| self.tree.subtree(b))
                .find(|b| !of(b) && seen(b) && self.focusable(*b))
        };
        block.is_some_and(|b| self.set_focus(window, b))
    }

    /// Whether B takes the focus: a field, a button, a list, a choice (its parts do not), or a presentation whose type has
    /// a default command.
    pub fn focusable(&self, b: BlockId) -> bool {
        use crate::control::Control;
        match self.tree.get(b).and_then(|n| n.mods.control) {
            Some(Control::Part(_)) => return false,
            Some(Control::Choice) => return true,
            Some(Control::Switch(_) | Control::Mark(_) | Control::Check(_) | Control::Radio(_)) => {
            }
            Some(Control::Dot(_) | Control::Disc(_)) | None => {}
        }
        // the row of an item is its list's, and what stands in it too: Tab stops at the list, and Enter there runs what the
        // selected item does
        let mut at = self.tree.get(b);
        while let Some(n) = at {
            if n.mods.item_row.is_some() {
                return false;
            }
            at = n.parent.and_then(|up| self.tree.get(up));
        }
        // a block that says what a click on it runs (a row with a `press`) takes the focus too: Enter runs it
        if self.tree.get(b).is_some_and(|n| n.mods.press.is_some()) {
            return true;
        }
        // the button of a drop-down is one stop of Tab; its rows are not
        if self
            .tree
            .get(b)
            .is_some_and(|n| matches!(n.mods.part_of, Some(crate::chooser::Part::Drop(_))))
        {
            return true;
        }
        match self.tree.get(b).map(|n| &n.kind) {
            Some(
                Kind::Input { .. }
                | Kind::Button { .. }
                | Kind::Each { windowed: true, .. }
                | Kind::View(_),
            ) => true,
            Some(Kind::Show { obj, .. }) => self
                .pres
                .by_type
                .get(obj.ty())
                .is_some_and(|p| p.default.is_some()),
            _ => false,
        }
    }

    /// Move window WINDOW's focus to the next focusable block in document order (BACK: the one before), wrapping.
    pub fn walk_focus(&mut self, window: u64, back: bool) -> bool {
        let order: Vec<BlockId> = self
            .instances
            .iter()
            .enumerate()
            .filter(|(i, _)| self.reaches(window, *i))
            .filter_map(|(_, x)| x.as_ref())
            .filter(|x| x.at.window == window)
            .flat_map(|x| self.tree.subtree(x.root))
            .filter(|b| self.focusable(*b) && self.lay.placed.contains_key(b))
            .collect();
        if order.is_empty() {
            return false;
        }
        let at = self
            .focused(window)
            .and_then(|f| order.iter().position(|b| *b == f));
        let n = order.len();
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.choose_block(window, order[next]);
        true
    }
}
