//! The shapes that `search.db` keeps as JSON in its `kept` rows (audit A3, 2026-12-18: a field that a later build adds
//! without a default makes the next build read nothing of the row of the one before: the consent is asked for again, an
//! installed model is taken for a missing one). The pinned lists are the fields that a stored value cannot be read
//! without; see `skuld::shape`.
//!
//! `Install` has an internal tag, and its failure and gone reasons have one too: such an enum names no place in its errors,
//! so each state is read from a seed that holds the tag (`required_paths_from`).
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no store is opened.

use super::download::Consent;
use super::install::{Gone, Install, InstallFailure};
use serde_json::json;
use skuld::shape::{assert_required, assert_required_from};

/// The consent that the user gave for a download.
#[test]
fn the_consent_needs_its_model_size_and_time() {
    assert_required::<Consent>("kept consent", &["at", "bytes", "model"]);
}

#[test]
fn an_installing_row_needs_its_start_run_and_way() {
    assert_required_from::<Install>(
        "kept install: installing",
        &json!({ "state": "installing" }),
        &["by", "run", "started", "state"],
    );
}

#[test]
fn an_installed_row_needs_only_its_sha() {
    assert_required_from::<Install>(
        "kept install: installed",
        &json!({ "state": "installed" }),
        &["sha", "state"],
    );
}

/// A failed row: the state needs a reason; the reasons are internally tagged too, so each is read from its own seed.
#[test]
fn a_failed_row_needs_its_reason() {
    assert_required_from::<Install>(
        "kept install: failed",
        &json!({ "state": "failed", "reason": { "kind": "interrupted" } }),
        &["reason", "state"],
    );
}

#[test]
fn an_install_failure_needs_its_detail_where_it_has_one() {
    for kind in ["download", "import"] {
        assert_required_from::<InstallFailure>(
            "kept install failure",
            &json!({ "kind": kind }),
            &["detail", "kind"],
        );
    }
    assert_required_from::<InstallFailure>(
        "kept install failure: interrupted",
        &json!({ "kind": "interrupted" }),
        &["kind"],
    );
}

#[test]
fn a_not_installed_row_needs_its_reason() {
    assert_required_from::<Install>(
        "kept install: not installed",
        &json!({ "state": "not-installed", "reason": { "kind": "file-gone", "file": "" } }),
        &["reason", "state"],
    );
    assert_required_from::<Gone>(
        "kept install: gone",
        &json!({ "kind": "file-gone" }),
        &["file", "kind"],
    );
}
