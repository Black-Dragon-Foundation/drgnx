//! Fields: a field writes its state cell directly on a commit; the IME's preedit is display-only (underlined) until it
//! is committed. Positions are chars, as `skel::ime::Surrounding` counts them.

use crate::block::BlockId;
use crate::host::Documents;

impl Documents {
    /// Field B's composition in progress (shown underlined, not in its state).
    pub fn preedit(&self, b: BlockId) -> Option<&str> {
        self.inp.preedit.get(&b).map(String::as_str)
    }
}
