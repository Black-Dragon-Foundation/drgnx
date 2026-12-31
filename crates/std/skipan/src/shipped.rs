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
//! title = "Zoom"          # the facts of its row on the settings page (`crate::Facts`)
//! group = "Look"          # one of `crate::GROUPS`
//! reach = "app"           # or "project"
//! # words, unit and choices are optional
//! ```

use crate::{Decoder, FactKind, Facts, GROUPS, Kind, Options, Reach, Settings, facts, parse_toml};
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
        let text = |field: &str| t.get(field).and_then(Value::as_str).map(str::trim);
        let required = |field: &str| {
            text(field)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| at(&format!("`{name}` has no {field}")))
        };
        let group = required("group")?;
        if !GROUPS.contains(&group) {
            return Err(at(&format!(
                "`{name}` has the group `{group}`, which is none of {}",
                GROUPS.join(", ")
            )));
        }
        let choices = facts::choices(t.get("choices")).ok_or_else(|| {
            at(&format!(
                "`{name}` has choices that are not value and words"
            ))
        })?;
        let facts = Facts {
            title: required("title")?.to_owned(),
            group: group.to_owned(),
            words: text("words").unwrap_or_default().to_owned(),
            unit: text("unit").unwrap_or_default().to_owned(),
            reach: Reach::from_name(required("reach")?)
                .ok_or_else(|| at(&format!("`{name}` has a reach that is not app or project")))?,
            doc: text("doc").unwrap_or_default().to_owned(),
            min,
            max,
            choices,
            kind: match kind {
                Kind::Bool => FactKind::Bool,
                Kind::Int => FactKind::Int,
                Kind::Float => FactKind::Float,
                Kind::List => FactKind::List,
                _ => FactKind::Str,
            },
        };
        let decoder = match facts.choices.is_empty() {
            true => range(name, kind, min, max)?,
            false => Some(one_of(name, &facts.choices)),
        };
        settings.define_with(
            name,
            kind,
            default,
            Options {
                decoder,
                ..Options::default()
            },
        )?;
        settings.set_facts(name, facts)?;
        keys.push(name.to_owned());
    }
    Ok(keys)
}

/// The decoder of a text with a closed set of values.
fn one_of(name: &str, choices: &[(String, String)]) -> Decoder {
    let values: Vec<String> = choices.iter().map(|(v, _)| v.clone()).collect();
    let message = format!("`{name}` is one of {}.", values.join(", "));
    Arc::new(move |v: &Value| match v.as_str() {
        Some(s) if values.iter().any(|c| c == s) => Ok(()),
        _ => Err(villa::Error::invalid(message.clone())),
    })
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
title = "Zoom"
group = "Look"
reach = "app"

[[setting]]
name = "font.code.family"
kind = "str"
default = "JetBrains Mono"
doc = "The code font."
title = "Code: family"
group = "Editor"
reach = "project"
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
                "[[setting]]\nname=\"a.b\"\nkind=\"str\"\ndefault=\"x\"\nmin=1\ndoc=\"d\"\ntitle=\"T\"\ngroup=\"Look\"\nreach=\"app\"\n",
                "not a number",
            ),
            (
                "[[setting]]\nname=\"a.b\"\nkind=\"int\"\ndefault=0\nmin=1\ndoc=\"d\"\ntitle=\"T\"\ngroup=\"Look\"\nreach=\"app\"\n",
                "refused by its decoder",
            ),
        ] {
            let e = define_shipped(&Settings::new(), bad).unwrap_err();
            assert!(format!("{e} {:?}", e.detail()).contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn a_table_with_no_title_group_or_reach_is_refused_with_its_name() {
        let fields = [
            ("title", "title = \"T\"\n"),
            ("group", "group = \"Look\"\n"),
            ("reach", "reach = \"app\"\n"),
        ];
        for (missing, _) in fields {
            let mut text =
                "[[setting]]\nname = \"a.b\"\nkind = \"bool\"\ndefault = true\ndoc = \"d\"\n"
                    .to_owned();
            for (field, line) in fields {
                if field != missing {
                    text.push_str(line);
                }
            }
            let e = define_shipped(&Settings::new(), &text).unwrap_err();
            assert!(
                e.to_string().contains(&format!("`a.b` has no {missing}")),
                "{missing}: {e}"
            );
        }
    }

    #[test]
    fn a_group_that_is_not_in_the_list_is_refused() {
        let text = "[[setting]]\nname = \"a.b\"\nkind = \"bool\"\ndefault = true\ndoc = \"d\"\ntitle = \"T\"\ngroup = \"Elsewhere\"\nreach = \"app\"\n";
        let e = define_shipped(&Settings::new(), text).unwrap_err();
        assert!(e.to_string().contains("Elsewhere"), "{e}");
    }

    const CHOICES: &str = "[[setting]]\nname = \"ui.theme\"\nkind = \"str\"\ndefault = \"dark\"\ndoc = \"The theme.\"\ntitle = \"Theme\"\ngroup = \"Look\"\nreach = \"app\"\nunit = \"u\"\nchoices = [{ value = \"dark\", words = \"Dark\" }, { value = \"light\", words = \"Light\" }]\n";

    #[test]
    fn a_value_that_is_no_choice_is_refused_with_the_choices() {
        saman::entry(|b| {
            let s = Settings::new();
            define_shipped(&s, CHOICES).unwrap();
            let e = s
                .set_override(b, "ui.theme", serde_json::json!("pink"), None, "t")
                .unwrap_err();
            let said = format!("{e} {:?}", e.detail());
            assert!(said.contains("dark") && said.contains("light"), "{said}");
        })
        .unwrap();
    }

    #[test]
    fn a_reader_gets_the_facts_of_a_key() {
        let s = Settings::new();
        define_shipped(&s, CHOICES).unwrap();
        let f = s.facts("ui.theme").unwrap();
        assert_eq!(
            (f.title.as_str(), f.group.as_str(), f.unit.as_str()),
            ("Theme", "Look", "u")
        );
        assert_eq!(f.doc, "The theme.");
        assert_eq!(f.choices[1], ("light".to_owned(), "Light".to_owned()));
        assert_eq!((f.min, f.max), (None, None));
        let z = Settings::new();
        define_shipped(&z, TEXT).unwrap();
        let zoom = z.facts("ui.zoom").unwrap();
        assert_eq!((zoom.min, zoom.max), (Some(1.0), Some(2.0)));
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
