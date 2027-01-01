//! Input: pointer events (a primary click runs the object's default command, a secondary one says its menu, a press
//! moved past the threshold starts a drag), keys (lists and fields first, then the keymap in the focus's context) and
//! text input for fields (the preedit is display-only until it is committed).

use std::cell::Cell;
use std::rc::Rc;

use crate::view::ViewModel;
use std::collections::HashMap;
use tafl::Obj;

use kvardi::Lp;
use tafl::{AnyObj, Engine, Key, Origin};

use crate::block::{BlockId, Kind};
use crate::drag::Drag;
use crate::host::Documents;

/// A pointer button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Primary,
    Secondary,
}

/// A pointer event in window WINDOW, at a point in logical px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PointerEv {
    Down {
        window: u64,
        at: (Lp, Lp),
        button: Button,
    },
    Move {
        window: u64,
        at: (Lp, Lp),
    },
    Up {
        window: u64,
        at: (Lp, Lp),
        button: Button,
    },
}

/// Text input for the focused field (the IME's events, and plain typed text as a commit).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TextEv {
    /// The text being composed, shown underlined in the field; not in its state. CURSOR is the input method's caret in
    /// it, as byte offsets (begin, end), both -1 when it hides the caret.
    Preedit { text: String, cursor: (i32, i32) },
    /// Text to insert at the cursor: the composition's result, or a typed character.
    Commit(String),
    /// Delete BEFORE chars before the cursor and AFTER chars after it.
    DeleteSurrounding { before: usize, after: usize },
}

/// The commands that an event offers and the objects they take (one, or the two of a drop), for the menu that the app
/// opens: no menu is kept here.
#[derive(Clone, PartialEq, Debug)]
pub struct Offer {
    pub commands: Vec<bod::CommandId>,
    pub args: Vec<AnyObj>,
}

/// Whether the documents used an event.
#[derive(Clone, PartialEq, Debug)]
pub enum Handled {
    Yes,
    No,
    /// A secondary click, or a drop that several commands take: the user has to choose one of them.
    Offers(Offer),
}

/// The input's store: the focus per window, the press and the drag in progress, the fields' compositions and the lists'
/// selections (one per list, or per group).
#[derive(Default)]
pub(crate) struct Input {
    /// Each window's focus. An entry whose block is gone is a focus that is nowhere.
    pub focus: HashMap<u64, Focus>,
    /// What each window's focus goes to when its block is built ([`Documents::focus_view`]). Any other move of the focus
    /// ends the wait.
    pub wanted: HashMap<u64, Wanted>,
    /// Where the list of a group in a window stands once it is built ([`Documents::put_list_at`]).
    pub places: HashMap<(u64, String), crate::layout::Anchor>,
    /// The block with a given focus in each window's frame that was built last, and in the frame that is on the screen
    /// ([`Documents::shown`]).
    pub drawn: HashMap<u64, BlockId>,
    pub seen: HashMap<u64, BlockId>,
    pub keymap: lykill::Keymap,
    pub press: Option<Press>,
    pub drag: Option<Drag>,
    pub lit: Vec<BlockId>,
    /// The blocks of the hover link between a block and its source line (`Documents::link`).
    pub linked: Vec<BlockId>,
    /// Each field's composed text, with the byte offset of the input method's caret in it (none: it hides the caret).
    pub preedit: HashMap<BlockId, (String, Option<usize>)>,
    /// Each field's selection and undo steps (`crate::field`), written by the field's one writer.
    pub edits: HashMap<BlockId, crate::field::FieldEdits>,
    pub selection: HashMap<String, Key>,
    /// What is selected in the words of the list of a group in a window: where it began, and where it goes to
    /// ([`Documents::press_words`]). A window has one at most.
    pub words: HashMap<(u64, String), (crate::picked::Spot, crate::picked::Spot)>,
    /// The type a command is picking an argument of, and the object picked.
    pub picking: Option<String>,
    pub picked: Option<AnyObj>,
    /// The block under each window's pointer that a click runs something on.
    pub hover: HashMap<u64, BlockId>,
    /// The block in each window whose menu is open: it has the quiet surface and a ring ([`Documents::mark_menu`]).
    pub menu_on: HashMap<u64, BlockId>,
    /// The overlays over each window, the topmost last: a layer, and a menu over it. The window's pointer and focus stay
    /// inside the topmost one.
    pub overlay: HashMap<u64, Vec<Overlay>>,
    /// The button of each window's open drop-down (`crate::chooser`).
    pub open: HashMap<u64, BlockId>,
    /// The number field that had each window's keys at the last frame.
    pub number_held: HashMap<u64, BlockId>,
    /// What the controls ended with, for the host, with the window.
    pub given: Vec<(u64, crate::chooser::Given)>,
}

/// An open overlay: its instance, and the focus it took, which comes back when it closes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Overlay {
    pub instance: crate::block::InstanceId,
    pub back: Option<Focus>,
    /// A list beside the typing: the keys stay where they are, and only the pointer and Tab are its own.
    pub list: bool,
}

/// A window's focused block, and who put the focus there (docs/develop/ui.md, "given" and "chosen").
#[derive(Clone, Copy, Debug)]
pub(crate) struct Focus {
    pub block: BlockId,
    /// `autofocus` put it there, and it follows `autofocus`; else the user chose it.
    pub given: bool,
}

/// What a window's focus waits for.
#[derive(Clone)]
pub(crate) enum Wanted {
    /// The block of the view that the cell holds (empty until the view is made).
    View(Rc<Cell<Option<Obj<ViewModel>>>>),
    /// The field of the group.
    Field(String),
    /// The windowed list of the group.
    List(String),
}

impl Wanted {
    pub(crate) fn is(&self, other: &Wanted) -> bool {
        match (self, other) {
            (Wanted::View(a), Wanted::View(b)) => Rc::ptr_eq(a, b),
            (Wanted::Field(a), Wanted::Field(b)) | (Wanted::List(a), Wanted::List(b)) => a == b,
            _ => false,
        }
    }
}

/// Where a window's keys were, by the user ([`Documents::keys_mark`]).
pub struct KeysMark {
    pub(crate) chosen: Option<crate::focus::Same>,
    pub(crate) wanted: Option<Wanted>,
}

/// A press not yet released.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Press {
    pub window: u64,
    pub at: (Lp, Lp),
    pub button: Button,
    pub block: Option<BlockId>,
}

impl Documents {
    /// A pointer event. A press notes what it hit; a move past the threshold with the primary button starts a drag of the
    /// pressed object; a release drops the drag, or clicks: the primary button focuses the block, gives a picked argument
    /// or runs the object's default command (a button's own), the secondary one answers with the object's menu.
    pub fn pointer(&mut self, e: &mut Engine, ev: PointerEv) -> Handled {
        match ev {
            PointerEv::Down { window, at, button } => {
                let block = self.hit(window, at).map(|h| h.blocks[0]);
                self.inp.press = Some(Press {
                    window,
                    at,
                    button,
                    block,
                });
                if block.is_some() {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            PointerEv::Move { window, at } => {
                let Some(p) = self.inp.press else {
                    return Handled::No;
                };
                if self.inp.drag.is_some() {
                    self.drag_to(at);
                    return Handled::Yes;
                }
                let far = (at.0.0 - p.at.0.0).hypot(at.1.0 - p.at.1.0) > self.shared.rules.drag_px;
                if p.window != window || p.button != Button::Primary || !far {
                    return Handled::No;
                }
                match p.block {
                    Some(b) if self.start_drag(e, b, p.at) => {
                        self.drag_to(at);
                        Handled::Yes
                    }
                    _ => Handled::No,
                }
            }
            PointerEv::Up { window, at, button } => {
                let press = self.inp.press.take();
                if self.inp.drag.is_some() {
                    return self.drop_at(e, window, at);
                }
                let Some(b) = press.filter(|p| p.button == button).and_then(|p| p.block) else {
                    return Handled::No;
                };
                if self.acts_at(window, at) != self.acting(&self.hit_of(b).blocks) {
                    return Handled::No;
                }
                self.click(e, window, b, button, at)
            }
        }
    }

    /// BLOCK of window WINDOW is drawn as the thing whose menu is open (none: the menu is closed); whether that changed. Of
    /// a list's item it is the row, which the selection is drawn on too.
    pub fn mark_menu(&mut self, window: u64, block: Option<BlockId>) -> bool {
        let block = block.map(|b| self.row_of_item(b));
        let old = match block {
            Some(b) => self.inp.menu_on.insert(window, b),
            None => self.inp.menu_on.remove(&window),
        };
        old != block
    }

    /// The block of window WINDOW that is drawn as the thing whose menu is open.
    pub fn menu_mark(&self, window: u64) -> Option<BlockId> {
        self.inp.menu_on.get(&window).copied()
    }

    /// The block a click at AT in window WINDOW acts on: the innermost button, block with a `press`, row or presented
    /// object there, else the innermost block. A press and a release on one such block are a click, wherever in it.
    pub fn acts_at(&self, window: u64, at: (Lp, Lp)) -> Option<BlockId> {
        self.acting(&self.hit(window, at)?.blocks)
    }

    /// [`Documents::acts_at`] among BLOCKS, innermost first.
    fn acting(&self, blocks: &[BlockId]) -> Option<BlockId> {
        blocks
            .iter()
            .copied()
            .find(|x| {
                self.tree.get(*x).is_some_and(|n| {
                    matches!(
                        n.kind,
                        Kind::Button { .. } | Kind::Item { .. } | Kind::Show { .. }
                    ) || n.mods.press.is_some()
                })
            })
            .or_else(|| blocks.first().copied())
    }

    /// A click of BUTTON on block B in window WINDOW, at AT. On a canvas, the shape under AT that presents an object
    /// is that object's; in a view, the presented decoration under AT.
    fn click(
        &mut self,
        e: &mut Engine,
        window: u64,
        b: BlockId,
        button: Button,
        at: (Lp, Lp),
    ) -> Handled {
        let target = self.hit_of(b);
        if let Some(f) = target.blocks.iter().find(|x| self.focusable(**x)) {
            self.choose_block(window, *f);
        }
        if button == Button::Primary && self.choose_click(e, window, &target.blocks) {
            return Handled::Yes;
        }
        let Some(obj) = self
            .shape_at(b, at)
            .or_else(|| self.deco_at(b, at))
            .or(target.object)
        else {
            if button == Button::Primary {
                self.press_button(e, &target.blocks);
            }
            return Handled::Yes;
        };
        match button {
            Button::Secondary => {
                return Handled::Offers(Offer {
                    commands: self.menu_of(obj),
                    args: vec![obj],
                });
            }
            Button::Primary => {
                if self.take_picked(&target.blocks, obj) || self.press_button(e, &target.blocks) {
                    return Handled::Yes;
                }
                if let Some(id) = self.default_of(obj)
                    && let Err(err) = self.run(e, &id, &[obj], Origin::User)
                {
                    tracing::warn!("the command `{id}` failed: {err}");
                }
            }
        }
        Handled::Yes
    }

    /// The pointer is at AT in window WINDOW, or left it (`None`): the block it is over that a click runs something on
    /// gets the hover surface (a disabled one does not). Whether that block changed, so that the window must be drawn
    /// again.
    pub fn hover(&mut self, window: u64, at: Option<(Lp, Lp)>) -> bool {
        let over = at.and_then(|at| self.hit(window, at)).and_then(|h| {
            let off = h
                .blocks
                .iter()
                .any(|x| self.tree.get(*x).is_some_and(|n| n.mods.disabled));
            if off {
                return None;
            }
            h.blocks.iter().copied().find(|x| {
                self.tree.get(*x).is_some_and(|n| {
                    matches!(n.kind, Kind::Button { .. })
                        || n.mods.press.is_some()
                        || matches!(
                            n.mods.part_of,
                            Some(crate::chooser::Part::Drop(_) | crate::chooser::Part::Row(..))
                        )
                })
            })
        });
        let old = match over {
            Some(b) => self.inp.hover.insert(window, b),
            None => self.inp.hover.remove(&window),
        };
        // the column of marks shows where a press would set a breakpoint
        let mark = at
            .and_then(|at| self.mark_at(window, at))
            .map(|(view, line)| (view.key(), line));
        let was = match mark {
            Some(mark) => self.text.hover_mark.insert(window, mark),
            None => self.text.hover_mark.remove(&window),
        };
        old != over || was != mark
    }

    /// A primary click at AT in window WINDOW sets the focus and the selection (the command it runs is the app's:
    /// [`Documents::press_at`]): a row of a list is selected and the list takes the focus, unless the field that drives
    /// that list has it; else the innermost block that takes the focus gets it. Whether anything changed.
    pub fn click_focus(&mut self, e: &mut Engine, window: u64, at: (Lp, Lp)) -> bool {
        let Some(h) = self.hit(window, at) else {
            return false;
        };
        let row = h
            .blocks
            .iter()
            .find_map(|l| match &self.tree.get(*l)?.kind {
                Kind::Each {
                    windowed: true,
                    items,
                    ..
                } => items
                    .iter()
                    .find(|(_, item)| h.blocks.contains(item))
                    .filter(|(_, item)| h.blocks.contains(&self.row_of_item(*item)))
                    .map(|(key, _)| (*l, *key)),
                _ => None,
            });
        self.inp.wanted.remove(&window);
        if self.choose_click(e, window, &h.blocks) {
            return true;
        }
        let before = self.focused(window);
        // a field in a row keeps the keys that its press gave it
        let field = self.field_lies_at(window, at).then(|| h.blocks[0]);
        // a click ends what is selected in the words of a list
        let words = self.inp.words.len();
        self.inp.words.retain(|(w, _), _| *w != window);
        let mut changed = self.inp.words.len() != words;
        let target = match row {
            Some((list, key)) => {
                changed |= self.selection(e, list) != Some(key);
                self.select(list, key);
                let driven = before.is_some_and(|f| self.group_list(f) == Some(list));
                field.or_else(|| (!driven).then_some(list))
            }
            None => h.blocks.iter().copied().find(|b| self.focusable(*b)),
        };
        if let Some(t) = target {
            // a click on the block that has the focus chooses it too
            changed |= before != Some(t);
            self.choose_block(window, t);
        }
        // a press in a view puts the cursor under the pointer, or jumps with its scroll bar
        if let Some(t) = h.blocks.iter().copied().find(|b| self.focusable(*b))
            && self.view_click(e, t, at)
        {
            changed = true;
        }
        changed
    }

    /// The command a click at AT in window WINDOW runs, and its object: the innermost button, or block that says what a
    /// click on it runs (`press`), at that point. The app runs it (a `bod` command is the app's, not a typed command's).
    /// A disabled block, or one under a disabled one, runs nothing.
    pub fn press_at(&self, window: u64, at: (Lp, Lp)) -> Option<(bod::CommandId, Option<AnyObj>)> {
        let h = self.hit(window, at)?;
        if h.blocks
            .iter()
            .any(|x| self.tree.get(*x).is_some_and(|n| n.mods.disabled))
        {
            return None;
        }
        h.blocks.iter().find_map(|x| {
            let n = self.tree.get(*x)?;
            match &n.kind {
                Kind::Button { cmd, arg, .. } => Some((cmd.clone(), *arg)),
                _ => n.mods.press.clone(),
            }
        })
    }

    /// A button among BLOCKS (innermost first) runs its command with its argument; whether there was one.
    fn press_button(&mut self, e: &mut Engine, blocks: &[BlockId]) -> bool {
        let Some((cmd, arg)) = blocks.iter().find_map(|x| {
            let n = self.tree.get(*x)?;
            match &n.kind {
                Kind::Button { cmd, arg, .. } => Some((cmd.clone(), *arg)),
                // a row, a card or a text that says what a click on it runs
                _ => n.mods.press.clone(),
            }
        }) else {
            return false;
        };
        if self.cmds.by_id.contains_key(&cmd) {
            let args: Vec<AnyObj> = arg.into_iter().collect();
            if let Err(err) = self.run(e, &cmd, &args, Origin::User) {
                tracing::warn!("the command `{cmd}` failed: {err}");
            }
        }
        true
    }

    /// The keymap keys resolve through.
    pub fn set_keymap(&mut self, k: lykill::Keymap) {
        self.inp.keymap = k;
    }
}
