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

    /// Row K is H high. The first row measured sets the estimate for the rows not measured.
    pub fn set(&mut self, k: Key, h: Lp) {
        if self.measured.is_empty() {
            self.estimate = h.0;
        }
        self.measured.insert(k, h.0);
    }

    /// Row K's height: measured, or the estimate.
    pub fn get(&self, k: Key) -> Lp {
        Lp(self.measured.get(&k).copied().unwrap_or(self.estimate))
    }

    /// The height of a row not measured.
    pub fn estimate(&self) -> Lp {
        Lp(self.estimate)
    }

    /// The rows measured.
    pub fn measured(&self) -> usize {
        self.measured.len()
    }

    /// The sum of N rows, of which the measured ones are among them.
    pub fn total(&self, n: usize) -> Lp {
        let rest = n.saturating_sub(self.measured.len()) as f32;
        Lp(self.measured.values().sum::<f32>() + rest * self.estimate)
    }

    /// Forget the rows not in KEEP (rows that left the list).
    pub fn retain(&mut self, keep: impl Fn(Key) -> bool) {
        self.measured.retain(|k, _| keep(*k));
    }
}
