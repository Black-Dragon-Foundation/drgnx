//! Features: named switches, each with its owner. A feature is the skipan setting `feature.<name>` (a bool, on by
//! default), so it is on or off at any level, with provenance. When one turns off, its owner is told and cleans up.

use std::collections::BTreeMap;

use serde_json::json;
use skipan::{Kind, Scope, Settings};

struct Feature {
    owner: String,
    on: Box<dyn Fn(bool) -> villa::Result<()>>,
    /// What the owner was last told; `None` before the first `sync`.
    told: Option<bool>,
}

#[derive(Default)]
pub struct Features {
    items: BTreeMap<String, Feature>,
}

/// The settings key of a feature.
pub fn feature_key(name: &str) -> String {
    format!("feature.{name}")
}

impl Features {
    pub fn new() -> Features {
        Features::default()
    }

    /// Defines the feature `name`, owned by `owner`. `on(true)` starts it and `on(false)` cleans it up; the owner
    /// is told at the first `sync` and whenever the setting changes its value.
    pub fn define(
        &mut self,
        name: &str,
        owner: &str,
        on: Box<dyn Fn(bool) -> villa::Result<()>>,
    ) -> villa::Result<()> {
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(villa::Error::invalid("A feature name has no spaces."));
        }
        if self.items.contains_key(name) {
            return Err(villa::Error::conflict(format!(
                "The feature `{name}` is already defined."
            )));
        }
        self.items.insert(
            name.to_string(),
            Feature {
                owner: owner.to_string(),
                on,
                told: None,
            },
        );
        Ok(())
    }

    /// Reads every feature's setting for `scope` and tells each owner whose value changed (the first time, every
    /// owner). The first error is returned after every owner was told.
    pub fn sync(&mut self, settings: &Settings, scope: &Scope) -> villa::Result<()> {
        let mut first: Option<villa::Error> = None;
        for (name, f) in &mut self.items {
            let key = feature_key(name);
            match settings.define(&key, Kind::Bool, json!(true)) {
                Ok(()) => {}
                Err(e) if e.kind() == villa::Kind::Conflict => {}
                Err(e) => {
                    first.get_or_insert(e);
                    continue;
                }
            }
            let now: bool = match settings.snapshot().get_in(&key, scope) {
                Ok(v) => v,
                Err(e) => {
                    first.get_or_insert(e);
                    continue;
                }
            };
            if f.told != Some(now) {
                match (f.on)(now) {
                    Ok(()) => f.told = Some(now),
                    Err(e) => {
                        first.get_or_insert(
                            e.with_detail(format!("feature `{name}`, owner {}", f.owner)),
                        );
                    }
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Whether `name` is on, as its owner was last told (off before the first `sync` and for an unknown name).
    pub fn is_on(&self, name: &str) -> bool {
        self.items.get(name).and_then(|f| f.told).unwrap_or(false)
    }

    /// Every feature and whether it is on.
    pub fn states(&self) -> impl Iterator<Item = (&str, bool)> {
        self.items
            .iter()
            .map(|(n, f)| (n.as_str(), f.told.unwrap_or(false)))
    }
}
