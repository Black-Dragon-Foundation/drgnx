//! Input: pointer events (a primary click runs the object's default command, a secondary one opens its menu, a press
//! moved past the threshold starts a drag), keys (lists and fields first, then the keymap in the focus's context) and
//! text input for fields (the preedit is display-only until it is committed).

use std::collections::HashMap;

use kvardi::Lp;
use tafl::{Engine, Key};

use crate::block::BlockId;
use crate::drag::Drag;
use crate::host::Documents;
use crate::menu::Menu;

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
    /// The text being composed, shown underlined in the field; not in its state.
    Preedit(String),
    /// Text to insert at the cursor: the composition's result, or a typed character.
    Commit(String),
    /// Delete BEFORE chars before the cursor and AFTER chars after it.
    DeleteSurrounding { before: usize, after: usize },
}

/// Whether the documents used an event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handled {
    Yes,
    No,
}

/// How far a press moves before it is a drag (logical px).
pub(crate) const DRAG_THRESHOLD: f32 = 4.0;

/// The input's store: the focus per window, the press and the drag in progress, the open menu, the fields'
/// compositions and the lists' selections (one per list, or per group).
#[derive(Default)]
pub(crate) struct Input {
    pub focus: HashMap<u64, BlockId>,
    pub keymap: lykill::Keymap,
    pub press: Option<Press>,
    pub drag: Option<Drag>,
    pub lit: Vec<BlockId>,
    pub menu: Option<Menu>,
    pub preedit: HashMap<BlockId, String>,
    pub selection: HashMap<String, Key>,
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
    /// A pointer event.
    pub fn pointer(&mut self, _e: &mut Engine, _ev: PointerEv) -> Handled {
        Handled::No
    }

    /// A key press in window WINDOW: the focused list or field first, then the keymap in the focus's context.
    pub fn key(&mut self, _e: &mut Engine, _window: u64, _ev: lykill::KeyEvent) -> Handled {
        Handled::No
    }

    /// Text input for window WINDOW's focused field.
    pub fn text_input(&mut self, _e: &mut Engine, _window: u64, _ev: TextEv) -> Handled {
        Handled::No
    }

    /// The keymap keys resolve through.
    pub fn set_keymap(&mut self, k: lykill::Keymap) {
        self.inp.keymap = k;
    }
}
