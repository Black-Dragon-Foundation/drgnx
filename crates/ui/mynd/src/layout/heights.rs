//! A list's row heights: the rows measured, an estimate for the rest (the uniform fast path: an unmeasured list is
//! its length times the estimate), and their sum. Keyed by the rows' keys, so an insert or a removal moves nothing.

use std::collections::HashMap;

use kvardi::Lp;
use tafl::Key;

/// The heights of a list's rows.
#[derive(Clone, Debug)]
pub struct Heights {
    estimate: f32,
    measured: HashMap<Key, f32>,
}

impl Heights {
    /// An estimate per unmeasured row.
    pub fn new(estimate: Lp) -> Heights {
        Heights {
            estimate: estimate.0,
            measured: HashMap::new(),
        }
    }

    /// Row K is H high.
    pub fn set(&mut self, k: Key, h: Lp) {
        self.measured.insert(k, h.0);
    }

    /// Row K's height: measured, or the estimate.
    pub fn get(&self, _k: Key) -> Lp {
        Lp(0.0)
    }

    /// The rows measured.
    pub fn measured(&self) -> usize {
        self.measured.len()
    }

    /// The sum of N rows, of which the measured ones are among them.
    pub fn total(&self, _n: usize) -> Lp {
        Lp(0.0)
    }

    /// Forget the rows not in KEEP (rows that left the list).
    pub fn retain(&mut self, keep: impl Fn(Key) -> bool) {
        self.measured.retain(|k, _| keep(*k));
    }
}
