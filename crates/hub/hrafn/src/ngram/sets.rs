//! Posting sets as sorted `u32` arrays (speed design §2.2): intersection by merge for similar sizes and by galloping
//! (exponential search of the small list's ids in the large one) when one list is over [`super::plan::GALLOP`] times
//! the other.

/// A AND B (both sorted ascending, without repeats).
pub fn intersect(_a: &[u32], _b: &[u32]) -> Vec<u32> {
    Vec::new()
}

/// A OR B (both sorted ascending, without repeats).
pub fn union(_a: &[u32], _b: &[u32]) -> Vec<u32> {
    Vec::new()
}
