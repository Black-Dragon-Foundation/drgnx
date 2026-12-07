//! Typed argument picking: a command asking for an argument of type T lights every visible presentation of T; a click
//! on one gives it.

use crate::block::BlockId;
use crate::host::Documents;

impl Documents {
    /// Light every visible presentation of type TY, for a command picking an argument; the lit blocks.
    pub fn pick(&mut self, _ty: &str) -> Vec<BlockId> {
        Vec::new()
    }
}
