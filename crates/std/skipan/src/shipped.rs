//! The settings a shipped defaults file defines (`settings/defaults.toml`, the `[[setting]]` tables): one data that the
//! hub and the editor both read, so each defines the same keys with the same kinds, defaults and ranges.
//!
//! ```toml
//! [[setting]]
//! name = "ui.zoom"
//! kind = "float"        # bool, int, float, str or list
//! default = 1.0
//! min = 1.0             # int and float only; both bounds are optional
//! max = 2.0
//! doc = "The app's zoom: 1.0 is 100 %."
//! ```

use crate::{Decoder, Kind, Options, Settings, parse_toml};
use serde_json::Value;
use std::sync::Arc;

/// Defines every `[[setting]]` table of TEXT (a defaults file) on SETTINGS and gives the keys, in the file's order.
/// A table that does not read (no name, a kind that is none of the five, a default that does not fit, no doc) is
/// refused with its place; nothing after it is defined.
pub fn define_shipped(settings: &Settings, text: &str) -> villa::Result<Vec<String>> {
    let root = parse_toml(text)?;
    let Some(Value::Array(tables)) = root.get("setting") else {
        return Ok(Vec::new());
    };
    let mut keys = Vec::with_capacity(tables.len());
    for (n, t) in tables.iter().enumerate() {
        let at =
            |why: &str| villa::Error::invalid(format!("defaults [[setting]] #{}: {why}", n + 1));
        let name = t
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| at("it has no name"))?;
        let kind = match t.get("kind").and_then(Value::as_str) {
            Some("bool") => Kind::Bool,
            Some("int") => Kind::Int,
            Some("float") => Kind::Float,
            Some("str") => Kind::Str,
            Some("list") => Kind::List,
            _ => {
                return Err(at(&format!(
                    "`{name}` has a kind that is not bool, int, float, str or list"
                )));
            }
        };
        let default = t
            .get("default")
            .cloned()
            .ok_or_else(|| at(&format!("`{name}` has no default")))?;
        if t.get("doc")
            .and_then(Value::as_str)
            .is_none_or(|d| d.trim().is_empty())
        {
            return Err(at(&format!("`{name}` has no doc")));
        }
        let (min, max) = (
            t.get("min").and_then(Value::as_f64),
            t.get("max").and_then(Value::as_f64),
        );
        let decoder = range(name, kind, min, max)?;
        settings.define_with(
            name,
            kind,
            default,
            Options {
                decoder,
                ..Options::default()
            },
        )?;
        keys.push(name.to_owned());
    }
    Ok(keys)
}

/// The decoder of a number's bounds, if it has any.
fn range(
    name: &str,
    kind: Kind,
    min: Option<f64>,
    max: Option<f64>,
) -> villa::Result<Option<Decoder>> {
    if min.is_none() && max.is_none() {
        return Ok(None);
    }
    if !matches!(kind, Kind::Int | Kind::Float) {
        return Err(villa::Error::invalid(format!(
            "defaults: `{name}` has a range but is not a number"
        )));
    }
    let (lo, hi) = (min.unwrap_or(f64::MIN), max.unwrap_or(f64::MAX));
    let message = match (min, max) {
        (Some(a), Some(b)) => format!("`{name}` is a number from {a} to {b}."),
        (Some(a), None) => format!("`{name}` is a number of {a} or more."),
        (None, Some(b)) => format!("`{name}` is a number of {b} or less."),
        (None, None) => String::new(),
    };
    Ok(Some(Arc::new(move |v: &Value| match v.as_f64() {
        Some(x) if x >= lo && x <= hi => Ok(()),
        _ => Err(villa::Error::invalid(message.clone())),
    })))
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    const TEXT: &str = r#"
[[setting]]
name = "ui.zoom"
kind = "float"
default = 1.0
min = 1.0
max = 2.0
doc = "The app's zoom."

[[setting]]
name = "font.code.family"
kind = "str"
default = "JetBrains Mono"
doc = "The code font."
"#;

    #[test]
    fn the_shipped_tables_define_their_keys_with_kinds_and_ranges() {
        saman::entry(|b| {
            let s = Settings::new();
            let keys = define_shipped(&s, TEXT).unwrap();
            assert_eq!(keys, ["ui.zoom", "font.code.family"]);
            assert_eq!(s.get::<f64>("ui.zoom").unwrap(), 1.0);
            assert_eq!(
                s.get::<String>("font.code.family").unwrap(),
                "JetBrains Mono"
            );
            assert!(
                s.set_override(b, "ui.zoom", serde_json::json!(3.0), None, "t")
                    .is_err()
            );
            assert!(
                s.set_override(b, "ui.zoom", serde_json::json!(1.5), None, "t")
                    .is_ok()
            );
        })
        .unwrap();
    }

    #[test]
    fn a_table_that_does_not_read_is_refused_with_its_place() {
        for (bad, says) in [
            (
                "[[setting]]\nkind=\"bool\"\ndefault=true\ndoc=\"d\"\n",
                "#1: it has no name",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"blob\"\ndefault=1\ndoc=\"d\"\n",
                "kind",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"bool\"\ndefault=true\n",
                "no doc",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"bool\"\ndoc=\"d\"\n",
                "no default",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"str\"\ndefault=\"x\"\nmin=1\ndoc=\"d\"\n",
                "not a number",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"int\"\ndefault=0\nmin=1\ndoc=\"d\"\n",
                "refused by its decoder",
            ),
        ] {
            let e = define_shipped(&Settings::new(), bad).unwrap_err();
            assert!(format!("{e} {:?}", e.detail()).contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn a_file_with_no_tables_defines_nothing() {
        assert!(
            define_shipped(&Settings::new(), "agents.default = \"x\"\n")
                .unwrap()
                .is_empty()
        );
    }
}
