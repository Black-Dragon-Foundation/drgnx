//! The settings' methods (unified-settings design §12; docs/develop/hub.md, "Settings history"):
//!
//! - `settings/record`: the editor reports a change of a settings file (the UI's, a hand edit's, your Lisp's effect)
//!   and the hub records it as one user-class transaction on entities of kind `option` (`norn::write::options`).
//!   The file stays the truth; the store keeps its history. A repository's `.drgnx/settings.toml` comes in through
//!   `graph/put-parsed` instead (the scan's door).
//! - Agents' changes (design §13; Task 32): the tools `settings_get` and `settings_change` ask the editor through two
//!   events, `settings/explain` ([`Explain`]) and `settings/proposed` ([`Proposed`]), and the editor answers with
//!   `settings/explained` and `settings/confirm`. The editor writes the file; the hub never does.

use super::method;
use crate::page::PageInfo;
use crate::registry::Method;
use crate::types::{Bounded, Cursor, JsonObject, Text};
use crate::wire::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// An option's id (`option:global:<var>`, `option:shared/<project>:…`; norn checks the grammar).
pub type OptionIdText = Bounded<String, 1024>;

/// One setting's change.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct OptionChange {
    pub id: OptionIdText,
    /// The new value as printed Lisp; `null` when the setting was removed. One that looks like a secret is recorded
    /// as a change with no value (`redacted`).
    #[serde(default)]
    pub value: Option<Text>,
    /// The file it is in (`settings.toml`, a workspace file).
    pub file: Bounded<String, 4096>,
    /// Its line there (none for a removed setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RecordParams {
    /// The changes of one write of one file (one project: the ids').
    pub changes: Bounded<Vec<OptionChange>, 1000>,
    /// `ui:settings`, `file:<name>` (a change drgnx did not make) or `lisp:<file>` (your Lisp's effect).
    pub tool: Bounded<String, 256>,
    /// The request's key (a hash of the file's stamp): a repeat answers the first answer and writes nothing.
    pub req: Bounded<String, 256>,
    /// The tx this change undoes (per-setting undo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverts: Option<u64>,
}

/// `settings/record`'s answer: the transaction.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordAnswer {
    pub tx: i64,
}

/// No whitespace or control character in S (a tool's name, a key).
fn plain(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Whether TOOL names one of the editor's doors: `ui:settings`, `file:<name>` or `lisp:<file>`.
pub fn is_record_tool(tool: &str) -> bool {
    tool == "ui:settings"
        || ["file:", "lisp:"]
            .iter()
            .any(|p| tool.strip_prefix(p).is_some_and(plain))
}

fn invalid(path: &str, message: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
}

fn check_record(p: &RecordParams) -> Result<(), Error> {
    if !is_record_tool(&p.tool) {
        return Err(invalid(
            "tool",
            "the tool is ui:settings, file:<name> or lisp:<file>",
        ));
    }
    if !plain(&p.req) {
        return Err(invalid(
            "req",
            "a request key: no whitespace or control character",
        ));
    }
    if p.changes.is_empty() {
        return Err(invalid("changes", "a record holds at least one change"));
    }
    Ok(())
}

/// Which file an agent's setting is in: `settings.toml` (global), the private workspace file or the shared
/// `.drgnx/settings.toml` of the session's project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SettingScope {
    Global,
    Private,
    Shared,
}

impl SettingScope {
    /// `global`, `private` or `shared`.
    pub fn parse(text: &str) -> Option<SettingScope> {
        match text {
            "global" => Some(SettingScope::Global),
            "private" => Some(SettingScope::Private),
            "shared" => Some(SettingScope::Shared),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SettingScope::Global => "global",
            SettingScope::Private => "private",
            SettingScope::Shared => "shared",
        }
    }
}

/// The `settings/proposed` event (to the editor): an agent's change under a grant, recorded as the proposed tx `tx`.
/// The editor checks it again, writes it to the file SCOPE names (under ROOT for a project's), and answers
/// `settings/confirm`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposed {
    pub tx: i64,
    pub scope: SettingScope,
    pub name: String,
    /// The value as printed Lisp: read as data by the hub, never evaluated.
    pub value: String,
    /// The session's folder: a job's task folder, or the checkout it started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Who asks (`agent:SID`).
    pub agent: String,
    pub reason: String,
}

/// What the editor did with a [`Proposed`] change, as the hub's editors' feed tells the settings tool that waits for
/// it. Not on the wire: the editor's side is `settings/confirm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAnswer {
    /// No editor is connected: the change stays proposed.
    NoEditor,
    /// The editor has it; no answer within the wait.
    Sent,
    /// The editor wrote it (`ok`), or refused it with its error (the tx is undone).
    Confirmed { ok: bool, error: Option<String> },
}

/// The `settings/explain` event (to the editor): an agent's `settings_get`; the editor answers `settings/explained`
/// with the same `req`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Explain {
    pub req: u64,
    pub scope: SettingScope,
    /// None: every setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ConfirmParams {
    /// The proposed tx of `settings/proposed`.
    pub tx: u64,
    /// The editor wrote the change; false: it refused it (the tx is undone).
    pub ok: bool,
    /// Why the editor refused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Bounded<String, 4096>>,
}

/// What `settings/confirm` did with the proposed tx.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConfirmState {
    Accepted,
    Reverted,
    /// A refusal met a later change of the same setting: nothing undone.
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmAnswer {
    pub state: ConfirmState,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ExplainedParams {
    /// The `req` of `settings/explain`.
    pub req: u64,
    /// One object per setting (`drgnx-settings-explain`'s answer).
    pub settings: Bounded<Vec<JsonObject>, 1000>,
}

/// `settings/get`: one setting and why it has its value.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetParams {
    /// The setting's key, such as `search.battery-gpu`.
    pub key: Bounded<String, 256>,
    /// The project's folder: its project files are read too. Without it only the user's levels count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 4096>>,
}

/// One level that sets a setting.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// `project-local`, `project`, `machine`, `user` or `default`.
    pub level: String,
    pub value: serde_json::Value,
    /// The file it is in (none for the shipped default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// A setting's value in effect, where it comes from, and every level that sets it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Got {
    pub key: String,
    /// The value in effect.
    pub value: serde_json::Value,
    /// The level and place it comes from, as a sentence ("user /home/…/settings.toml:3").
    pub from: String,
    /// Every level that sets it, the one that wins first; the shipped default is last.
    pub layers: Vec<Layer>,
}

/// `settings/set`: a value in one level's file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParams {
    pub key: Bounded<String, 256>,
    /// The value as JSON, checked by the setting's own decoder.
    pub value: super::config::SettingValue,
    /// `user`, `machine`, `project` (the repository's `.drgnx/settings.toml`, never a key a repository may not set) or
    /// `project-local` (the user's own file for the project).
    pub level: String,
    /// The project's folder: needed by `project` and `project-local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 4096>>,
}

/// `settings/list`: every setting of a project, a page at a time.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// The project's folder: its project files are read too. Without it only the user's levels count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 4096>>,
    /// The `next` of the page before; without it the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    /// The most rows of the page (1 to 256; 200 when none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// The rows of a page of `settings/list` when none are asked for, and the most.
pub const LIST_DEFAULT_LIMIT: u32 = 200;
pub const LIST_MAX_LIMIT: u32 = 256;

/// A value a text may have, with its words.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub value: String,
    pub words: String,
}

/// What one level says about a setting.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListedLayer {
    pub level: String,
    pub value: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A level that cannot take a setting, and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cannot {
    pub level: String,
    pub why: String,
}

/// One setting of `settings/list`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Listed {
    pub key: String,
    pub title: String,
    pub group: String,
    pub words: String,
    pub unit: String,
    pub choices: Vec<Choice>,
    /// `app`: one value for all projects; `project`: a project can have its own.
    pub reach: String,
    /// `bool`, `int`, `float`, `str`, `list` or `table`.
    pub kind: String,
    pub doc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// The value in effect.
    pub value: serde_json::Value,
    /// The levels that set it, the one that wins first; the shipped value is last.
    pub layers: Vec<ListedLayer>,
    pub cannot: Vec<Cannot>,
}

/// A settings file that cannot be read.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileProblem {
    pub level: String,
    pub file: String,
    pub why: String,
}

/// A page of `settings/list`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ListAnswer {
    pub settings: Vec<Listed>,
    /// Given with each page.
    pub problems: Vec<FileProblem>,
    #[serde(flatten)]
    pub page: PageInfo,
}

/// `settings/unset`: take a setting out of one level's file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnsetParams {
    pub key: Bounded<String, 256>,
    /// `user`, `machine`, `project` or `project-local`.
    pub level: String,
    /// The project's folder: needed by `project` and `project-local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Bounded<String, 4096>>,
}

/// What `settings/set` wrote.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDone {
    pub key: String,
    pub level: String,
    /// The file written.
    pub file: String,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "settings/get", SettingsGet(GetParams) -> Got,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "one setting's value in effect, the level and place it comes from, and every level that sets it (project-local, project, machine, user, the shipped default), the winner first",
        ),
        method!(
            "settings/set", SettingsSet(SetParams) -> SetDone,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "set one setting in the user's, the machine's, a project's own or the repository's settings file (`Settings::set`); a key a repository may not set is refused at `project` with the reason; a value the setting's decoder refuses is refused with its path",
        ),
        method!(
            "settings/list", SettingsList(ListParams) -> ListAnswer,
            size: Paged { default: LIST_DEFAULT_LIMIT, max: LIST_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "every setting with its facts, its value in effect, what each level says with its file and line, the levels that cannot take it and why, and the settings files that cannot be read; a page at a time (cursor, limit)",
        ),
        method!(
            "settings/unset", SettingsUnset(UnsetParams) -> SetDone,
            size: Small,
            classes: [User], writes: false, program: Never at "settings",
            doc: "take one setting out of the user's, the machine's, a project's own or the repository's settings file: the value then comes from the levels below; a key that is not there gives the same answer and writes nothing",
        ),
        method!(
            "settings/record", SettingsRecord(RecordParams) -> RecordAnswer,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "Emacs-era, re-decide at B1: one write of a settings file recorded as one user-class tx on kind option (data {value, file, line}; null value: removed; a value that looks like a secret is never stored: no value, redacted true), its tool the editor's door (ui:settings, file:<name>, lisp:<file>), keyed by req so a retry is one tx; the project from the ids",
            check: check_record,
        ),
        method!(
            "settings/confirm", SettingsConfirm(ConfirmParams) -> ConfirmAnswer,
            size: Small,
            classes: [User], writes: true, program: Answer,
            doc: "Emacs-era, re-decide at B1: the editor's answer to settings/proposed: ok accepts the agent's proposed tx (the editor wrote the file), else it is reverted (blocked when a later change of the setting came first); the agent gets a message either way; only a proposed tx of the tool mcp:settings_change",
        ),
        method!(
            "settings/explained", SettingsExplained(ExplainedParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "Emacs-era, re-decide at B1: the editor's answer to settings/explain (one object per setting) for the settings_get waiting on req; false when none waits (it timed out)",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::find;
    use serde_json::json;

    #[test]
    fn the_tool_is_one_of_the_editors_doors() {
        for t in [
            "ui:settings",
            "file:settings.el",
            "file:workspaces/x.el",
            "lisp:config.el",
        ] {
            assert!(is_record_tool(t), "{t}");
        }
        for t in [
            "",
            "ui:",
            "ui:other",
            "file:",
            "lisp:",
            "file:a b",
            "lisp:x\n",
            "scan",
            "import",
            "mcp:settings_change",
            "proto:settings/record",
        ] {
            assert!(!is_record_tool(t), "{t:?}");
        }
        let m = find("settings/record").unwrap();
        let ok = json!({"changes": [{"id": "option:global:fill-column", "value": "80", "file": "settings.el", "line": 3}],
                        "tool": "ui:settings", "req": "r1"});
        assert!((m.decode)(&ok).is_ok());
        let removed = json!({"changes": [{"id": "option:global:x", "value": null, "file": "settings.el"}],
                             "tool": "file:settings.el", "req": "r2", "reverts": 7});
        assert!((m.decode)(&removed).is_ok());
        for (key, bad, path) in [
            ("tool", json!("scan"), "tool"),
            ("req", json!("a b"), "req"),
            ("req", json!(""), "req"),
            ("changes", json!([]), "changes"),
        ] {
            let mut p = ok.clone();
            p[key] = bad;
            assert_eq!(
                (m.decode)(&p).err().unwrap().path.as_deref(),
                Some(path),
                "{key}"
            );
        }
    }
}
