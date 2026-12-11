//! Menus: an object's commands (a secondary click), or the commands a drop may run when there are several; the
//! default first.

use bod::CommandId;
use tafl::AnyObj;

use crate::host::Documents;

/// An open menu: its commands in order and the objects each runs with.
#[derive(Clone, PartialEq, Debug)]
pub struct Menu {
    pub commands: Vec<CommandId>,
    pub args: Vec<AnyObj>,
}

impl Documents {
    /// The menu open now.
    pub fn menu_open(&self) -> Option<&Menu> {
        self.inp.menu.as_ref()
    }
}
