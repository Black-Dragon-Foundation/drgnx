//! The fields of a record's text only the user may set (`docs/develop/records.md`, "Who edits a mirror"): a change of
//! one by an agent is refused, and one nobody claimed waits for the user's confirm.

/// Fields only the user may set.
pub const USER_ONLY_FIELDS: [&str; 1] = ["matrix"];

/// The lines of TEXT that set a field only the user may set ([`USER_ONLY_FIELDS`]), in order.
fn user_only_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| {
            let t = l
                .trim_start()
                .trim_start_matches(['-', '*', '+', '#', ':', ' '])
                .to_lowercase();
            USER_ONLY_FIELDS.iter().any(|f| {
                t.strip_prefix(f)
                    .is_some_and(|r| r.trim_start().starts_with([':', '=']))
            })
        })
        .collect()
}

/// TEXT sets a field only the user may set.
pub fn touches_user_only(text: &str) -> bool {
    !user_only_lines(text).is_empty()
}

/// A and B set the fields only the user may set to the same values (both may set none).
pub fn same_user_only(a: &str, b: &str) -> bool {
    user_only_lines(a) == user_only_lines(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `matrix:` line in any list or heading form is a user-only line; the same lines on both sides are no change.
    #[test]
    fn matrix_lines_are_user_only() {
        assert!(touches_user_only("- **Matrix:** allow"));
        assert!(touches_user_only("matrix = deny"));
        assert!(!touches_user_only("the matrix of a task"));
        assert!(same_user_only("a\nmatrix: x\n", "b\nmatrix: x\n"));
        assert!(!same_user_only("matrix: x", "matrix: y"));
    }
}
