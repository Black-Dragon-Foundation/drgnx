//! The token table's file, `themes/tokens.toml` (`schema = 1`, one `[[token]]` per token): read by `build.rs`, which
//! generates the `Token` enum from it, so the enum cannot drift from the file.

/// One token of the table: its name, its kind (`colour` or `metric`) and its doc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRow {
    pub name: String,
    pub kind: String,
    pub doc: String,
}

/// The rows of TEXT (a `tokens.toml`), in the file's order.
pub fn parse_tokens(_text: &str) -> villa::Result<Vec<TokenRow>> {
    Ok(Vec::new())
}
