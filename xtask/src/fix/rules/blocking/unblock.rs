//! Rule `unblock`: the reverse of `blocking`. A function that takes the token but has no blocking step left gives it
//! up, and its callers stop passing it.

use super::super::super::{Diag, Outcome, Rule, Tree};

/// The rule.
pub struct Unblock;

impl Rule for Unblock {
    fn name(&self) -> &'static str {
        "unblock"
    }

    fn lints(&self) -> &[&'static str] {
        &["unused_variables", "E0061"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        _d: &Diag,
        _all: &[Diag],
        _file: &syn::File,
        _text: &str,
        _tree: &Tree<'_>,
    ) -> Outcome {
        Outcome::Skip
    }
}
