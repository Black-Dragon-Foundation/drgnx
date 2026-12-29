//! The shapes that the vordr crate keeps as JSON (audit A3, 2026-12-18: a field that a later build adds without a default
//! makes the next build refuse the rows of the one before). The pinned lists are the fields that a stored value cannot be
//! read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no file is opened.

use crate::evidence::Evidence;
use crate::facts::Facts;
use crate::rows::Row;
use skuld::shape::assert_required;

/// The facts that a job's evidence and its queue file (`leidangr` `queued.rs`) keep.
#[test]
fn the_facts_need_all_four_words() {
    assert_required::<Facts>("facts", &["env_stamp", "platform", "selector", "tree_key"]);
}

/// One row of a job's log, kept in the job's `summary.json` and in evidence.
#[test]
fn a_row_needs_only_its_name_and_verdict() {
    assert_required::<Row>("row", &["name", "verdict"]);
}

/// A piece of evidence, kept as a record.
#[test]
fn a_piece_of_evidence_needs_only_its_kind_task_facts_and_time() {
    assert_required::<Evidence>(
        "evidence",
        &[
            "at",
            "facts",
            "facts.env_stamp",
            "facts.platform",
            "facts.selector",
            "facts.tree_key",
            "kind",
            "task",
        ],
    );
}
