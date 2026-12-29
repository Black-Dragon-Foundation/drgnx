//! The settings as a process of the hub that has no store of them reads them (docs/develop/hub.md, "Services"): the hub
//! makes the data from [`Settings`], and [`View`] gives the same reads from it, with no writer. Both sides have the same
//! definitions, because they are one build.

use super::Settings;
use crate::overrides::{self, Override};
use crate::{RUNTIME, RuntimeValues, defaults, load, providers};
use runstav::methods::gateway::ProviderConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use skipan::{Level, Scope, SettingsSnapshot};
use std::collections::BTreeMap;
use std::path::Path;

/// What crosses to the process.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    generation: u64,
    /// The settings that the service declares: it gets no other.
    names: Vec<String>,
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

/// Whether NAMES, as a service declares them, hold NAME. A declared name that ends in `.*` holds each name under it.
fn declares<'a>(mut names: impl Iterator<Item = &'a str>, name: &str) -> bool {
    names.any(|n| match n.strip_suffix('*') {
        Some(prefix) if prefix.ends_with('.') => name.starts_with(prefix),
        _ => n == name,
    })
}

/// The settings at one generation of the hub's, read only.
pub struct View {
    stack: SettingsSnapshot,
    values: RuntimeValues,
    projects: BTreeMap<String, Vec<Override>>,
    served: Vec<Folders>,
    generation: u64,
    names: Vec<String>,
}

impl View {
    /// The view that DATA ([`Settings::view_data`]) holds.
    pub fn new(data: &Value) -> villa::Result<View> {
        let data = Data::deserialize(data)
            .map_err(|_| villa::Error::invalid("the settings data does not read"))?;
        let stack = load::build_stack(&load::Kv::default(), &Default::default())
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
            names: data.names,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The settings that the service declares.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The stack as it crossed: the entries of the declared keys, for a reader that takes a whole group of them.
    pub fn stack(&self) -> &SettingsSnapshot {
        &self.stack
    }

    fn declared(&self, name: &str) -> villa::Result<()> {
        if declares(self.names.iter().map(String::as_str), name) {
            return Ok(());
        }
        Err(villa::Error::invalid(format!(
            "the service does not declare the setting {name}"
        )))
    }

    /// The gateway's table of providers (`Current::loaded.providers`), for a service that declares `ai.providers`.
    pub fn providers(&self) -> villa::Result<Vec<ProviderConfig>> {
        self.declared("ai.providers")?;
        Ok(providers::table(&defaults().presets, &self.values.ai_providers).0)
    }

    /// NAME's value for PROJECT, and whether PROJECT sent its values, for a setting that the service declares. With no
    /// project it is the value in effect (`Current::loaded.values`); with one, as [`Settings::effective`]. A file of
    /// the project that the hub refused and that can say another value is an error, never a fallback.
    pub fn effective(&self, name: &str, project: Option<&str>) -> villa::Result<(Value, bool)> {
        self.declared(name)?;
        let unknown = || villa::Error::invalid(format!("no runtime setting {name}"));
        let Some(project) = project else {
            let value = overrides::to_json(name, &self.values).ok_or_else(unknown)?;
            return Ok((value, true));
        };
        if let Some(why) = self.unread_in(name, project) {
            return Err(villa::Error::invalid(format!(
                "`{name}` of the project is not known: {why}"
            )));
        }
        let key = self.project_key(Some(project));
        let project = key.as_deref();
        let seen = project.is_none_or(|p| self.projects.contains_key(p));
        let value = effective_in(&self.stack, name, &super::scope(project)).ok_or_else(unknown)?;
        Ok((value, seen))
    }

    /// As [`Settings::project_value`], for a setting that the service declares.
    pub fn project_value(&self, name: &str, project: &str) -> villa::Result<Option<Value>> {
        self.declared(name)?;
        let set = self.projects.get(project);
        Ok(set.and_then(|set| own_value(set, name)))
    }

    /// As [`Settings::values_everywhere`], for a setting that the service declares: a value that does not read is an
    /// error.
    pub fn values_everywhere(&self, name: &str) -> villa::Result<Vec<Value>> {
        let mut all = vec![self.effective(name, None)?.0];
        for project in self.projects.keys() {
            all.extend(self.project_value(name, project)?);
        }
        Ok(all)
    }

    /// As [`Settings::strict`], for a setting that the service declares.
    pub(crate) fn strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        self.declared(name)?;
        let key = self.project_key(Some(project));
        strict_in(&self.stack, name, &super::scope(key.as_deref()))
    }

    /// Why a file of PROJECT can say another value of NAME than the one here; the file's text does not cross.
    pub fn unread_in(&self, name: &str, project: &str) -> Option<String> {
        let key = self.project_key(Some(project));
        match self.stack.unread_in(name, &super::scope(key.as_deref())) {
            Some((Level::Project | Level::ProjectLocal, why)) => Some(why.to_string()),
            _ => None,
        }
    }

    /// Where the file is that [`View::unread_in`] names, and the line of the entry when it is known.
    pub fn unread_place(&self, name: &str, project: &str) -> Option<(String, Option<u32>)> {
        let key = self.project_key(Some(project));
        match self.stack.unread_place(name, &super::scope(key.as_deref())) {
            Some((Level::Project | Level::ProjectLocal, path, line)) => {
                Some((path.to_string(), line))
            }
            _ => None,
        }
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

/// NAME's value in SCOPE of STACK for a reader that must not go on with a fallback, and whether it is the one of the
/// repository's file. An error while a file of the project does not read, or its entry of NAME: it names the file and what
/// belongs there, and quotes nothing of the file, whose lines can hold a secret.
fn strict_in(stack: &SettingsSnapshot, name: &str, scope: &Scope) -> villa::Result<(Value, bool)> {
    if let Some((Level::Project | Level::ProjectLocal, _)) = stack.unread_in(name, scope) {
        let why = match stack.unread_place(name, scope) {
            Some((_, path, Some(line))) => format!("{path}:{line} is not {}", wanted(name)),
            Some((_, path, None)) => format!("{path} does not read"),
            None => "a settings file of the project does not read".to_owned(),
        };
        return Err(villa::Error::invalid(format!(
            "`{name}` of the project is not known: {why}"
        )));
    }
    let value = effective_in(stack, name, scope)
        .ok_or_else(|| villa::Error::invalid(format!("no runtime setting {name}")))?;
    let from = stack.provenance_in(name, scope)?.level;
    Ok((value, from == Level::Project))
}

/// What a value of the setting NAME is, in words: the first plain value that the one decoder takes for it says it.
fn wanted(name: &str) -> &'static str {
    // a table before a list: some tables can be written as a list too
    let words = [
        (Value::from(false), "a boolean"),
        (Value::from(1), "a number"),
        (Value::from(""), "a string"),
        (Value::Object(serde_json::Map::new()), "a table"),
        (Value::Array(Vec::new()), "a list"),
    ];
    words
        .into_iter()
        .find(|(v, _)| overrides::from_json(name, v, &mut RuntimeValues::default()).is_ok())
        .map_or("a value of this setting", |(_, word)| word)
}

/// NAME's value in a project's own SET: the last one of the set.
pub(super) fn own_value(set: &[Override], name: &str) -> Option<Value> {
    set.iter()
        .rev()
        .find(|o| o.name == name)
        .map(|o| o.value.clone())
}

/// NOTE ([`SettingsSnapshot::refused`]) with the declared keys only and none of a file's text, which can quote a line
/// that holds a secret.
fn hide(note: &mut Value, declared: &impl Fn(&str) -> bool) {
    const WHY: &str =
        "the hub refused settings.toml of this level; its log and `drgnx doctor` say why";
    if note.get("file").is_some() {
        note["file"] = Value::from(WHY);
    }
    if let Some(lines) = note.get_mut("lines").and_then(Value::as_object_mut) {
        lines.retain(|key, _| declared(key));
    }
    if let Some(keys) = note.get_mut("keys").and_then(Value::as_object_mut) {
        keys.retain(|key, _| declared(key));
        keys.values_mut().for_each(|why| *why = Value::from(WHY));
    }
}

impl Settings {
    /// NAME's value in effect for PROJECT, and whether it is the one of the repository's file ([`strict_in`]).
    pub(crate) fn strict(&self, name: &str, project: &str) -> villa::Result<(Value, bool)> {
        let key = self.project_key(Some(project));
        strict_in(&self.stack.snapshot(), name, &super::scope(key.as_deref()))
    }

    /// What a [`View`] is made of, as plain JSON, for a service that declares the settings NAMES.
    pub fn view_data(&self, names: &[&str]) -> Value {
        // read before the values: a change that comes while they are read moves it past this one, and is sent again
        let generation = *self.view_moved.borrow();
        let current = self.current();
        let declared = |name: &str| declares(names.iter().copied(), name);
        let values = RUNTIME
            .iter()
            .filter(|s| declared(s.name))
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
                    let mut set = overrides.scope(Some(p)).unwrap_or_default().to_vec();
                    set.retain(|o| declared(&o.name));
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
        let mut entries = snapshot.entries();
        entries.retain(|e| e["key"].as_str().is_some_and(declared));
        let mut refused = snapshot.refused();
        refused.iter_mut().for_each(|note| hide(note, &declared));
        let data = Data {
            generation,
            names: names.iter().map(|n| (*n).to_string()).collect(),
            entries,
            refused,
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
