//! The token table's file, `themes/tokens.toml` (`schema = 1`, one `[[token]]` per token): read by `build.rs`, which
//! generates the `Token` enum from it, so the enum cannot drift from the file.

use std::collections::BTreeSet;

/// The table format this crate reads.
const SCHEMA: u32 = 1;

/// One token of the table: its name, its kind (`colour` or `metric`) and its doc.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenRow {
    pub name: String,
    pub kind: String,
    pub doc: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    schema: u32,
    token: Vec<TokenRow>,
}

/// The rows of TEXT (a `tokens.toml`), in the file's order. Another schema, a key the file does not know, a name twice
/// and a kind other than `colour` or `metric` are errors.
pub fn parse_tokens(text: &str) -> villa::Result<Vec<TokenRow>> {
    let table: Table = toml::from_str(text).map_err(|e| {
        villa::Error::invalid("tokens.toml could not be read.").with_detail(e.to_string())
    })?;
    if table.schema != SCHEMA {
        return Err(villa::Error::invalid(format!(
            "tokens.toml has schema {}: this build reads schema {SCHEMA}.",
            table.schema
        )));
    }
    let mut seen = BTreeSet::new();
    for row in &table.token {
        if !seen.insert(row.name.as_str()) {
            return Err(villa::Error::invalid(format!(
                "tokens.toml names `{}` twice.",
                row.name
            )));
        }
        if row.kind != "colour" && row.kind != "metric" {
            return Err(villa::Error::invalid(format!(
                "tokens.toml: `{}` has the kind `{}`: colour or metric.",
                row.name, row.kind
            )));
        }
    }
    Ok(table.token)
}
