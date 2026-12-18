//! The shapes of a project's saved-searches file (audit A3, 2026-12-18: a field that a later build adds without a default
//! makes the next build read nothing of the file of the one before: the user's saved and recent searches are gone). The
//! pinned lists are the fields that a stored value cannot be read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no file is opened.

use super::{Kept, Stored};
use runstav::methods::search::SearchScope;
use skuld::shape::assert_required;

/// The file itself: every part of it has a default.
#[test]
fn the_saved_searches_file_needs_nothing() {
    assert_required::<Stored>("saved searches file", &[]);
}

/// A saved search: its name and its search (`recent` holds the same search without a name).
#[test]
fn a_saved_search_needs_its_name_and_query() {
    assert_required::<Kept>(
        "saved search",
        &[
            "name",
            "search",
            "search.query",
            "search.query.mode",
            "search.query.name",
            "search.query.pattern",
            "search.query.question",
            "search.query.text",
        ],
    );
}

/// The scope of a search (an option in it).
#[test]
fn a_search_scope_needs_only_its_kind() {
    assert_required::<SearchScope>("saved search scope", &["kind"]);
}
