//! The shape of the saved budget (audit A3, 2026-12-18: a field that a later build adds without a default makes the next
//! build read nothing of the saved limits and spending of the one before). The pinned lists are the fields that a stored
//! value cannot be read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no store is opened.

use super::{Saved, SavedMeter};
use skuld::shape::assert_required;

/// The saved budget (the record `budget` of the graph).
#[test]
fn the_saved_budget_needs_only_its_limits_spent_and_parents() {
    assert_required::<Saved>(
        "saved budget",
        &[
            "limits",
            "limits[][][].amount",
            "limits[][][].unit",
            "parents",
            "spent",
            "spent[][][].amount",
            "spent[][][].unit",
        ],
    );
}

/// A provider's meter in it (under a default there).
#[test]
fn a_saved_meter_needs_only_its_provider_and_history() {
    assert_required::<SavedMeter>("saved budget meter", &["history", "provider"]);
}
