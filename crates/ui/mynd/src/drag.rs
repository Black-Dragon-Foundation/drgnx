//! Typed drag and drop: a drag carries its object's type and reference, with text and `text/uri-list` fallbacks for
//! other apps. Every visible presentation of a type U with a command taking (T, U) is a target and is lit.

use bod::CommandId;
use tafl::AnyObj;

use crate::block::BlockId;
use crate::host::Documents;

/// A drag in progress.
#[derive(Clone, PartialEq, Debug)]
pub struct Drag {
    pub ty: &'static str,
    pub obj: AnyObj,
    pub text: String,
    pub uris: Vec<String>,
}

impl Documents {
    /// The drag in progress.
    pub fn drag(&self) -> Option<&Drag> {
        self.inp.drag.as_ref()
    }

    /// The blocks lit as drop targets of the drag in progress, or of a command picking an argument.
    pub fn lit(&self) -> &[BlockId] {
        &self.inp.lit
    }

    /// The commands a T dropped on block B runs, the type's default first.
    pub fn drop_commands(&self, _t: &str, _b: BlockId) -> Vec<CommandId> {
        Vec::new()
    }
}
