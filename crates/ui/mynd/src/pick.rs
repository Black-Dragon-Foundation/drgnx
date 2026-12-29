//! Typed argument picking: a command asking for an argument of type T lights every visible presentation of T; a
//! primary click on one gives it ([`Documents::picked`]).

use tafl::AnyObj;

use crate::block::BlockId;
use crate::host::Documents;

impl Documents {
    /// Light every visible presentation of type TY, for a command picking an argument; the lit blocks.
    pub fn pick(&mut self, ty: &str) -> Vec<BlockId> {
        self.inp.lit = self
            .visible_shows()
            .into_iter()
            .filter(|b| self.object(*b).is_some_and(|o| o.ty() == ty))
            .collect();
        self.inp.picking = Some(ty.to_string());
        self.inp.picked = None;
        self.inp.lit.clone()
    }

    /// The type of the argument a command is picking now, while a pick is on.
    pub fn picking(&self) -> Option<&str> {
        self.inp.picking.as_deref()
    }

    /// The argument picked since the last [`Documents::pick`], taken.
    pub fn picked(&mut self) -> Option<AnyObj> {
        self.inp.picked.take()
    }

    /// The pick ends with no argument: nothing is lit any more.
    pub fn end_pick(&mut self) {
        self.inp.picking = None;
        self.inp.lit.clear();
        self.inp.picked = None;
    }
    /// A click on BLOCKS (innermost first) showing OBJ while a pick is on: when one of them is lit, OBJ is picked, the
    /// pick ends and the click is used.
    pub(crate) fn take_picked(&mut self, blocks: &[BlockId], obj: AnyObj) -> bool {
        if self.inp.picking.is_none() || !blocks.iter().any(|b| self.inp.lit.contains(b)) {
            return false;
        }
        self.inp.picking = None;
        self.inp.lit.clear();
        self.inp.picked = Some(obj);
        true
    }
}
