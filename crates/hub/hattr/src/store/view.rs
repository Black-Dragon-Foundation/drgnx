//! The settings as a process of the hub that has no store of them reads them (docs/develop/hub.md, "Services"): the hub
//! makes the data from [`Settings`], and [`View`] gives the same reads from it, with no writer. Both sides have the same
//! definitions, because they are one build.

use super::Settings;
use crate::overrides::{self, Override};
use crate::{RUNTIME, RuntimeValues, defaults, load, providers};
use runstav::methods::gateway::ProviderConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use skipan::{Scope, SettingsSnapshot};
use std::collections::BTreeMap;
use std::path::Path;

/// What crosses to the process.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    generation: u64,
    /// The stack's values ([`SettingsSnapshot::entries`]).
    entries: Vec<Value>,
    /// The files that the last read did not take in whole ([`SettingsSnapshot::refused`]).
    refused: Vec<Value>,
    /// The values in effect for no project: they hold the last good ones of a file that does not read, too.
    values: BTreeMap<String, Value>,
    /// The projects whose set the editor sent, each with it.
    projects: BTreeMap<String, Vec<Override>>,
    served: Vec<Folders>,
}

/// A served project's folders, as a caller may name it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Folders {
    id: String,
    worktree: String,
    main: String,
}

/// The settings at one generation of the hub's, read only.
pub struct View {
    stack: SettingsSnapshot,
    values: RuntimeValues,
    projects: BTreeMap<String, Vec<Override>>,
    served: Vec<Folders>,
    generation: u64,
}

impl View {
    /// The view that DATA ([`Settings::view_data`]) holds.
    pub fn new(data: &Value) -> villa::Result<View> {
        let data = Data::deserialize(data)
            .map_err(|_| villa::Error::invalid("the settings data does not read"))?;
        let stack = load::build_stack(&load::Kv::default())
            .snapshot()
            .with_entries(&data.entries, &data.refused, data.generation)?;
        let mut values = defaults().values.clone();
        for (name, value) in &data.values {
            overrides::from_json(name, value, &mut values).map_err(|r| {
                villa::Error::invalid(format!("the value of {name}: {}", r.message))
            })?;
        }
        Ok(View {
            stack,
            values,
            projects: data.projects,
            served: data.served,
            generation: data.generation,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The runtime values in effect for no project (`Current::loaded.values`).
    pub fn values(&self) -> &RuntimeValues {
        &self.values
    }

    /// The gateway's table of providers (`Current::loaded.providers`).
    pub fn providers(&self) -> Vec<ProviderConfig> {
        providers::table(&defaults().presets, &self.values.ai_providers).0
    }

    /// As [`Settings::values_for`].
    pub fn values_for(&self, project: Option<&str>) -> RuntimeValues {
        let key = self.project_key(project);
        load::values_in(&self.stack, &super::scope(key.as_deref()))
    }

    /// As [`Settings::effective`].
    pub fn effective(&self, name: &str, project: Option<&str>) -> Option<(Value, bool)> {
        let key = self.project_key(project);
        let project = key.as_deref();
        let seen = project.is_none_or(|p| self.projects.contains_key(p));
        Some((
            effective_in(&self.stack, name, &super::scope(project))?,
            seen,
        ))
    }

    /// As [`Settings::project_value`].
    pub fn project_value(&self, name: &str, project: &str) -> Option<Value> {
        own_value(self.projects.get(project)?, name)
    }

    fn project_key(&self, project: Option<&str>) -> Option<String> {
        let served = self
            .served
            .iter()
            .map(|f| (f.id.as_str(), Path::new(&f.worktree), Path::new(&f.main)));
        Some(key_of(project?, served))
    }
}

/// The id that PROJECT names among the SERVED (id, worktree, main checkout): itself when it is one, else the project
/// whose folder it is; any other name stays.
pub(super) fn key_of<'a>(
    project: &str,
    mut served: impl Iterator<Item = (&'a str, &'a Path, &'a Path)> + Clone,
) -> String {
    if served.clone().any(|(id, ..)| id == project) {
        return project.to_string();
    }
    let folder = Path::new(project);
    served
        .find(|(_, worktree, main)| *worktree == folder || *main == folder)
        .map_or(project, |(id, ..)| id)
        .to_string()
}

/// NAME's value in SCOPE of STACK, as JSON of its runtime type; none for a name that is not a runtime setting.
pub(super) fn effective_in(stack: &SettingsSnapshot, name: &str, scope: &Scope) -> Option<Value> {
    let raw = stack.value_in(name, scope).ok()?;
    let mut values = RuntimeValues::default();
    overrides::from_json(name, &raw, &mut values).ok()?;
    overrides::to_json(name, &values)
}

/// NAME's value in a project's own SET: the last one of the set.
pub(super) fn own_value(set: &[Override], name: &str) -> Option<Value> {
    set.iter()
        .rev()
        .find(|o| o.name == name)
        .map(|o| o.value.clone())
}

impl Settings {
    /// What a [`View`] is made of, as plain JSON.
    pub fn view_data(&self) -> Value {
        // read before the values: a change that comes while they are read moves it past this one, and is sent again
        let generation = *self.view_moved.borrow();
        let current = self.current();
        let values = RUNTIME
            .iter()
            .filter_map(|s| {
                let value = overrides::to_json(s.name, &current.loaded.values)?;
                Some((s.name.to_string(), value))
            })
            .collect();
        let projects = {
            let overrides = saman::lock(&self.overrides);
            overrides
                .projects()
                .map(|p| {
                    let set = overrides.scope(Some(p)).unwrap_or_default().to_vec();
                    (p.to_string(), set)
                })
                .collect()
        };
        let served = saman::lock(&self.served)
            .iter()
            .map(|(id, s)| Folders {
                id: id.clone(),
                worktree: s.worktree.to_string_lossy().into_owned(),
                main: s.main.to_string_lossy().into_owned(),
            })
            .collect();
        let snapshot = self.stack.snapshot();
        let data = Data {
            generation,
            entries: snapshot.entries(),
            refused: snapshot.refused(),
            values,
            projects,
            served,
        };
        serde_json::to_value(data).unwrap_or_else(|e| {
            tracing::error!("the settings data is not plain data: {e}");
            Value::Null
        })
    }

    /// The generation of the data: it moves with each change of what [`Settings::view_data`] gives.
    pub fn view_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.view_moved.subscribe()
    }
}
