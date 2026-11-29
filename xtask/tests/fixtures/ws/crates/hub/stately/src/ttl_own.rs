use std::collections::BTreeMap;

/// A date this file defines itself is not a clock's `Instant`.
pub struct Instant(pub f64);

pub struct Targets {
    pub by_item: BTreeMap<String, Instant>,
}
