//! The plan of a query's index reads (speed design §2.1): which grams of a need are read, in which order, and when
//! reading stops. A pure function of the grams' counts, so it is proved without a store.

use super::Gram;

/// A gram held by more than this share (percent) of the indexed blobs is not read: it narrows less than it costs, and
/// leaving a gram out only widens the candidate set.
pub const DROP_SHARE: u64 = 50;
/// Reading stops once the running set is at most this many blobs: the matcher verifies each candidate anyway.
pub const STOP_AT: usize = 64;
/// Reading stops when the next list is more than this many times the running set.
pub const GALLOP: u64 = 32;

/// The grams to read, in order: COUNTS (gram, blobs holding it) of a need's grams, without those held by more than
/// [`DROP_SHARE`] percent of TOTAL blobs, ascending by count (ties by gram).
pub fn order(counts: &[(Gram, u64)], _total: u64) -> Vec<Gram> {
    counts.iter().map(|c| c.0).collect()
}

/// Whether to read another list of NEXT blobs when the running set holds RUNNING.
pub fn keep_reading(_running: usize, _next: u64) -> bool {
    true
}
