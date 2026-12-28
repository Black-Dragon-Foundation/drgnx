//! The controls that the kit draws whole: a choice of several (one part of it is on) and a switch.

use tafl::{AnyObj, Rd};

use crate::block::BlockId;
use crate::host::Documents;
use crate::ui::{BlockRef, Ui};

impl Ui<'_> {
    /// A choice of several, named NAME: PARTS are each a command and its word, and ON computes which one is on.
    pub fn choice(
        &mut self,
        _name: &str,
        _parts: &[(&str, &str)],
        _on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        self.row(|_| {})
    }

    /// A switch, named NAME, that runs CMD; ON computes whether it is on.
    pub fn toggle(&mut self, _name: &str, _cmd: &str, _on: impl Fn(&Rd) -> bool + 'static) {}
}

impl Documents {
    /// The command of the part beside the one that is on, in the choice that has the focus of window WINDOW.
    pub fn choice_step(
        &self,
        _window: u64,
        _back: bool,
    ) -> Option<(bod::CommandId, Option<AnyObj>)> {
        None
    }

    /// The block that a typed text goes to in window WINDOW.
    pub fn text_target(&self, _window: u64) -> Option<BlockId> {
        None
    }
}
