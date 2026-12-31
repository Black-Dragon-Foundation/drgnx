//! The editor's runtime settings (unified-settings design §11.1; docs/develop/hub.md, "Settings"):
//!
//! - `config/settings`: the values of the runtime settings a client holds (a workspace's), per project
//!   or global.  The hub keeps each set as the last good one and, with `settings.toml`, works out what is in effect.
//!   It replaces `config/providers` (the provider table is now the settings').
//! - `config/changed`: `settings.toml` may have changed; the hub looks at its stamp now.

use super::tasks::ProjectName;
use super::{Empty, method};
use crate::registry::Method;
use crate::types::Bounded;
use crate::wire::{Error, ErrorCode};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

const MAX_VALUE_BYTES: usize = 65536;

fn check_settings(p: &SettingsParams) -> Result<(), Error> {
    for (i, o) in p.overrides.iter().enumerate() {
        if o.value.0.to_string().len() > MAX_VALUE_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidParams,
                "a value is at most 64 KiB as JSON",
            )
            .with_path(format!("overrides[{i}].value")));
        }
    }
    Ok(())
}

/// A runtime setting's value: JSON of its runtime type, at most 64 KiB as JSON (the hub checks it against the type).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct SettingValue(pub Value);

impl JsonSchema for SettingValue {
    fn schema_name() -> Cow<'static, str> {
        "SettingValue".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": ["object", "array", "string", "number", "boolean", "null"],
                      "maxItems": 32768,
                      "description": "JSON of the setting's runtime type (an alist is an object): at most 64 KiB (65536 bytes as JSON)"})
    }
}

/// One runtime setting's value.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SettingOverride {
    /// A runtime setting's name (`ai.providers`, …); another name is refused.
    pub name: Bounded<String, 128>,
    /// The value as JSON of the setting's runtime type (an alist is an object, a plist an object).
    pub value: SettingValue,
    /// Where it comes from (a file, `lisp:<file>`, a workspace).
    pub source: Bounded<String, 256>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SettingsParams {
    /// The project these values are for; none for the global ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectName>,
    /// The whole set for that project (it replaces the one before; an empty list clears it).
    pub overrides: Bounded<Vec<SettingOverride>, 64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SettingsApplied {
    pub applied: u64,
    /// The overrides of trust keys the hub holds for the user's answer (`config/settings-confirm`); the value of
    /// such a key is unchanged until then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<SettingPending>,
}

/// An override the hub holds for the user: what the client's card shows.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingPending {
    /// What `config/settings-confirm` names.
    pub id: String,
    pub key: String,
    /// The value in force now, and where it comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<SettingValue>,
    pub old_from: String,
    pub new: SettingValue,
    /// Who asked: the override's `source`.
    pub origin: String,
    /// The project, or none for all projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsConfirmParams {
    /// The `pending` id of a held override.
    pub id: Bounded<String, 64>,
    /// Whether the user allows it.
    pub allow: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsConfirmed {
    /// Whether the value was applied.
    pub applied: bool,
}

/// `config/style`: the writing style in effect.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StyleParams {
    /// The project's folder: its project files are read too. Without it only the user's levels count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 4096>>,
}

/// The writing style in effect (`ai.writing-style`, docs/guide/writing-style.md): none when the setting is empty.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StyleAnswer {
    /// The style's name; absent when there is no style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The style's text, for the editor to put into the system message of a `chat` request. The `edit`, `complete` and
    /// `embed` roles get no style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "config/style", ConfigStyle(StyleParams) -> StyleAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the writing style in effect (the setting `ai.writing-style` for the project): its name and text, for the editor's `chat` request; none when the setting is empty; a name that no style has is refused with the names that exist",
        ),
        method!(
            "config/settings", ConfigSettings(SettingsParams) -> SettingsApplied,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "Emacs-era, re-decide at B1: the editor's runtime settings values per project (or global), each set kept as last good; a bad value is refused with its path; replaces config/providers",
            check: check_settings,
        ),
        method!(
            "config/settings-confirm", ConfigSettingsConfirm(SettingsConfirmParams) -> SettingsConfirmed,
            size: Small,
            classes: [User], writes: false, program: Answer,
            doc: "the user's answer to an override `config/settings` held (its `pending` id): allowed, the value applies; denied, it is dropped with a notice; an id nothing waits on (answered, timed out after two minutes, lost in a restart) is refused",
        ),
        method!(
            "config/changed", ConfigChanged(Empty) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "Emacs-era, re-decide at B1: settings.el may have changed: its stamp is checked now",
        ),
    ]
}
