//! The shape of the cause that a taken batch keeps as JSON (audit A3, 2026-12-18: a field that a later build adds without
//! a default makes the next build read nothing of the rows of the one before). The pinned list is the fields that a
//! stored value cannot be read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no store is opened.

use crate::Cause;
use skuld::shape::assert_required;

/// A cause says what it knows: each part of it is optional, so a row of any older build reads.
#[test]
fn a_cause_needs_nothing() {
    assert_required::<Cause>("batch cause", &[]);
}
