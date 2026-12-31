//! The registry: every method of the hub protocol with its classes, its params and result types (and so their JSON
//! Schemas), whether it writes work.db, and a line of doc (design 4.3).  It is the one source: the JSON and the method
//! table are printed from it (`ratatoskr methods --json|--markdown`, [`methods_json_text`], [`markdown_table`]) and no
//! copy of either is kept in git.

use crate::cap::Caps;
use crate::decode;
use crate::events::events;
use crate::methods::{self, Params};
use crate::wire::{Error, ErrorCode};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::{LazyLock, OnceLock};

/// The protocol this hub speaks, and the oldest it still serves.
pub const PROTO: u32 = 1;
pub const PROTO_MIN: u32 = 1;
/// The records layout: 2 is JSON (design 4.5).
pub const RECORDS: u32 = 2;
/// The work.db schema this code knows: the one number (`norn::schema::SCHEMA` is this). A file of schema 20 to 23 is
/// moved forward by the schema manager (a backup first); a file of any other schema is refused.
pub const SCHEMA: u32 = 25;

/// What a connection proved (design 4.2): `user` a valid `hello` proof, `agent` the agent socket it came in on,
/// `service` nothing.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    User,
    Agent,
    Service,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::User => "user",
            Class::Agent => "agent",
            Class::Service => "service",
        }
    }
}

/// A method's params, decoded, and the dotted paths of the keys it dropped (the answer's `ignored`).
pub type Decoded = (Params, Vec<String>);

/// How a method's answer stays inside [`crate::line::REPLY_BUDGET`] (docs/develop/hub.md, "Reply size"): each method
/// declares one class, and the registry's tests read its types to check the class is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// The result type has no list or text that grows: every array has `maxItems` in its schema.
    Small,
    /// The params embed [`crate::page::Page`] and the result [`crate::page::PageInfo`]: a page ends at `limit` items
    /// (default `default`, at most `max`) or at the byte budget.
    Paged { default: u32, max: u32 },
    /// A read of a byte range: the params give where to start and `max_bytes` (default `default_bytes`, at most
    /// `REPLY_BUDGET`), and the result says where the next read starts.
    Ranged { default_bytes: u32 },
    /// The result names a file or an artifact and its size; the client reads the bulk itself.
    Handle,
    /// A subscription: the data comes as events, and each event is inside the budget.
    Live,
}

impl Size {
    /// The class as a word, as `ratatoskr methods --json` prints it.
    pub fn word(self) -> &'static str {
        match self {
            Size::Small => "small",
            Size::Paged { .. } => "paged",
            Size::Ranged { .. } => "ranged",
            Size::Handle => "handle",
            Size::Live => "live",
        }
    }
}

/// What a program of an agent may do with a method (docs/develop/hub.md, "What a program of an agent may do").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromProgram {
    /// As any program of the account.
    Free,
    /// As any program of the account; the write is the agent's.
    AsAgent,
    /// It needs the user's yes, or a right that the user gave.
    Asks,
    /// Only the user does this.
    Never,
    /// It answers a question of the user: only the user's editor.
    Answer,
}

impl FromProgram {
    /// The word as the class matrix and the method table have it.
    pub fn word(self) -> &'static str {
        match self {
            FromProgram::Free => "free",
            FromProgram::AsAgent => "as-agent",
            FromProgram::Asks => "asks",
            FromProgram::Never => "never",
            FromProgram::Answer => "answer",
        }
    }
}

/// One method.
pub struct Method {
    pub name: &'static str,
    /// The classes that may call it.
    pub classes: &'static [Class],
    /// It writes work.db.
    pub writes: bool,
    /// The row's word for a program of an agent; a row with none is read as `never` ([`Method::word`]).
    pub from_program: Option<FromProgram>,
    /// Where the user does this in the editor, when the editor has a place for it.
    pub place: Option<&'static str>,
    /// The service that serves it; none: the hub. A row may name one only when no gate of the hub reads its params
    /// (the hub forwards them undecoded).
    pub served_by: Option<crate::service::Service>,
    /// How its answer stays inside the reply budget.
    pub size: Size,
    /// The [`Params`] variant its params decode to (one per method: [`Params::VARIANTS`]).
    pub variant: &'static str,
    pub doc: &'static str,
    pub params: fn() -> Schema,
    pub result: fn() -> Schema,
    /// The typed params and the dotted paths of the keys dropped; a bad value is `invalid-params` with its path.
    pub decode: fn(&Value) -> Result<Decoded, Error>,
    /// A result decoded into the result type and encoded again: strict, so an unknown key is an error with its
    /// path (the registry stays complete), and a `null` list comes out `[]`.
    pub check_result: fn(&Value) -> Result<Value, Error>,
}

impl Method {
    pub fn allows(&self, class: Class) -> bool {
        self.classes.contains(&class)
    }

    /// What a program of an agent may do with it.
    pub fn word(&self) -> FromProgram {
        self.from_program.unwrap_or(FromProgram::Never)
    }
}

static REGISTRY: LazyLock<Vec<Method>> = LazyLock::new(|| {
    let mut v = methods::all();
    v.sort_by_key(|m| m.name);
    v
});

/// Every method, sorted by name.
pub fn registry() -> &'static [Method] {
    &REGISTRY
}

/// The caps of each method's result (index as in [`registry`]), built from its schema the first time one is asked for.
/// The registry is static, so a cap never goes stale.
static RESULT_CAPS: LazyLock<Vec<OnceLock<Caps>>> =
    LazyLock::new(|| registry().iter().map(|_| OnceLock::new()).collect());

/// The caps of METHOD's result: where each list of it is cut ([`Caps::cut`]); none for a method the registry does not
/// know.
pub fn result_caps(method: &str) -> Option<&'static Caps> {
    let all = registry();
    let i = all.binary_search_by_key(&method, |m| m.name).ok()?;
    Some(RESULT_CAPS[i].get_or_init(|| Caps::of(&(all[i].result)().to_value())))
}

/// The method called `name`.
pub fn find(name: &str) -> Option<&'static Method> {
    let all = registry();
    all.binary_search_by_key(&name, |m| m.name)
        .ok()
        .map(|i| &all[i])
}

/// The params that make METHOD's answer smaller: the ones of its params object that bound a count or a size, or
/// start a read later (a `too-large` error names them).  Empty for a method the registry does not know.
pub fn narrowing_params(method: &str) -> Vec<String> {
    const NARROWS: [&str; 10] = [
        "limit",
        "cursor",
        "top",
        "after",
        "n",
        "from",
        "at",
        "max_bytes",
        "tail_bytes",
        "offset",
    ];
    let Some(m) = find(method) else {
        return Vec::new();
    };
    let schema = (m.params)();
    let Some(props) = schema
        .as_value()
        .get("properties")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    NARROWS
        .iter()
        .filter(|n| props.contains_key(**n))
        .map(|n| (*n).to_string())
        .collect()
}

/// `T`'s JSON Schema (2020-12), named types under `$defs`.
pub fn schema_of<T: JsonSchema>() -> Schema {
    SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>()
}

/// serde names a missing field in its message only (an unknown one is in the path already): put it at the end of
/// the path, so `{}` for a method that needs `id` is refused at `id`.
fn field_in_path(mut e: Error) -> Error {
    if let Some(field) = e
        .message
        .strip_prefix("missing field `")
        .and_then(|r| r.split('`').next())
    {
        e.path = Some(match e.path.take() {
            Some(p) => format!("{p}.{field}"),
            None => field.to_string(),
        });
    }
    e
}

/// `v` as the params type `T` (`decode::typed`), a missing field named in the path.
pub fn decode_params<T: DeserializeOwned>(v: &Value) -> Result<(T, Vec<String>), Error> {
    decode::typed::<T>(v).map_err(field_in_path)
}

/// `v` as the result or event type `T`, encoded again.  What does not fit is `internal` with its path.
pub fn check_as<T: DeserializeOwned + Serialize>(v: &Value) -> Result<Value, Error> {
    let t: T = serde_path_to_error::deserialize(v).map_err(|e| {
        field_in_path(
            Error::new(ErrorCode::Internal, e.inner().to_string())
                .with_path_opt(e.path().iter().next().map(|_| e.path().to_string())),
        )
    })?;
    serde_json::to_value(&t).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))
}

/// The registry as `ratatoskr methods --json` prints it: `{proto, proto_min, records, schema, methods, events}`.
pub fn methods_json() -> Value {
    let methods: Vec<Value> = registry()
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "classes": m.classes.iter().map(|c| c.name()).collect::<Vec<_>>(),
                "writes": m.writes,
                "served_by": served_by(m),
                "size": size_json(m.size),
                "doc": m.doc,
                "params": (m.params)().to_value(),
                "result": (m.result)().to_value(),
            })
        })
        .collect();
    let events: Vec<Value> = events()
        .iter()
        .map(|e| json!({"name": e.name, "doc": e.doc, "data": (e.data)().to_value()}))
        .collect();
    // what the envelope of an answer and of an event adds to `result` and `data`
    let envelope = json!({"truncated": schema_of::<Vec<crate::cap::Truncated>>().to_value()});
    sorted(json!({
        "proto": PROTO, "proto_min": PROTO_MIN, "records": RECORDS, "schema": SCHEMA,
        "methods": methods, "events": events, "envelope": envelope,
    }))
}

/// METHOD's `served_by` word.
fn served_by(m: &Method) -> &'static str {
    m.served_by.map_or("hub", crate::service::Service::name)
}

/// A size class as the JSON of `ratatoskr methods --json` has it.
fn size_json(s: Size) -> Value {
    match s {
        Size::Paged { default, max } => json!({"class": "paged", "default": default, "max": max}),
        Size::Ranged { default_bytes } => {
            json!({"class": "ranged", "default_bytes": default_bytes})
        }
        other => json!({"class": other.word()}),
    }
}

/// `methods_json()` as `ratatoskr methods --json` prints it: pretty, keys sorted, a newline at the end.
pub fn methods_json_text() -> String {
    let mut s = serde_json::to_string_pretty(&methods_json()).expect("JSON");
    s.push('\n');
    s
}

/// `v` with every object's keys in order (whatever map serde_json was built with).
fn sorted(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut pairs: Vec<(String, Value)> = o.into_iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(pairs.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// The Markdown table of the registry, as `drgnx methods --markdown` prints it (the docs point to the command and
/// keep no copy).  The schemas' keys are sorted first (as the JSON's are): a build where serde_json
/// keeps insertion order (the ACP schema crate turns its `preserve_order` on in the hub's build) prints the same table.
pub fn markdown_table() -> String {
    let mut s = String::from(
        "| Method | Class | From a program of an agent | Params | Result | Writes |\n|---|---|---|---|---|---|\n",
    );
    for m in registry() {
        let classes: Vec<&str> = m.classes.iter().map(|c| c.name()).collect();
        s.push_str(&format!(
            "| `{}` | {} | {} | `{}` | `{}` | {} |\n",
            m.name,
            classes.join(", "),
            m.word().word(),
            cell(&schema_words(&sorted((m.params)().to_value()), true)),
            cell(&schema_words(&sorted((m.result)().to_value()), false)),
            if m.writes { "yes" } else { "no" },
        ));
    }
    s
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// A root schema in words: `{a: T, b?: T}` an object (`?`: may be absent or null), `[T]` a list, `A | B` either,
/// a name a named type (docs/develop/hub.md, "Types").  Params are spelled out; a result object of more than five
/// keys is its type's name.
fn schema_words(root: &Value, params: bool) -> String {
    let empty = Map::new();
    let defs = root
        .get("$defs")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let w = Words { defs, params };
    let props = root
        .get("properties")
        .and_then(Value::as_object)
        .map_or(0, Map::len);
    match root.get("title").and_then(Value::as_str) {
        Some(title) if !params && props > 5 => title.to_string(),
        _ => w.words(root),
    }
}

struct Words<'a> {
    defs: &'a Map<String, Value>,
    params: bool,
}

impl Words<'_> {
    fn words(&self, s: &Value) -> String {
        let Some(o) = s.as_object() else {
            return if s == &Value::Bool(false) {
                "never"
            } else {
                "any"
            }
            .into();
        };
        if let Some(r) = o.get("$ref").and_then(Value::as_str) {
            let name = r.trim_start_matches("#/$defs/");
            let def = self.defs.get(name).unwrap_or(&Value::Null);
            let is_enum = def.get("enum").is_some() || def.get("oneOf").is_some();
            let is_object = def.get("properties").is_some();
            return if is_enum || (self.params && is_object) {
                self.words(def)
            } else {
                name.to_string()
            };
        }
        if let Some(e) = o.get("enum").and_then(Value::as_array) {
            return e
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(" | ");
        }
        if let Some(c) = o.get("const") {
            return c.to_string();
        }
        for k in ["anyOf", "oneOf"] {
            if let Some(alts) = o.get(k).and_then(Value::as_array) {
                return alts
                    .iter()
                    .map(|a| self.words(a))
                    .collect::<Vec<_>>()
                    .join(" | ");
            }
        }
        match o.get("type") {
            Some(Value::Array(types)) => types
                .iter()
                .filter_map(Value::as_str)
                .map(|t| self.typed(t, o))
                .collect::<Vec<_>>()
                .join(" | "),
            Some(Value::String(t)) => self.typed(t, o),
            _ => "any".into(),
        }
    }

    fn typed(&self, t: &str, o: &Map<String, Value>) -> String {
        match t {
            "object" => match o.get("properties").and_then(Value::as_object) {
                Some(props) => {
                    let required: Vec<&str> = o
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|r| r.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let fields: Vec<String> = props
                        .iter()
                        .map(|(k, v)| {
                            if required.contains(&k.as_str()) {
                                format!("{k}: {}", self.words(v))
                            } else {
                                format!("{k}?: {}", self.words(&without_null(v)))
                            }
                        })
                        .collect();
                    format!("{{{}}}", fields.join(", "))
                }
                // a struct with no fields (no params) is `{}`; a map of anything an object
                None if o.get("additionalProperties").is_none() => "{}".into(),
                None => "object".into(),
            },
            "array" => {
                if let Some(items) = o.get("prefixItems").and_then(Value::as_array) {
                    let parts: Vec<String> = items.iter().map(|i| self.words(i)).collect();
                    format!("[{}]", parts.join(", "))
                } else {
                    format!(
                        "[{}]",
                        o.get("items").map_or("any".into(), |i| self.words(i))
                    )
                }
            }
            "integer" if o.get("minimum").and_then(Value::as_f64) == Some(0.0) => "natnum".into(),
            other => other.into(),
        }
    }
}

/// An optional key's schema without its `null` alternative (the `?` says it).
fn without_null(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        if let Some(Value::Array(types)) = o.get_mut("type") {
            types.retain(|t| t != "null");
            if types.len() == 1 {
                let t = types.remove(0);
                o.insert("type".into(), t);
            }
        }
        for k in ["anyOf", "oneOf"] {
            if let Some(Value::Array(alts)) = o.get_mut(k) {
                alts.retain(|a| a.get("type") != Some(&json!("null")));
                if alts.len() == 1 {
                    return alts.remove(0);
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    fn repo(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(rel)
    }

    #[test]
    fn the_registry_is_sorted_and_complete() {
        saman::entry(|_| {
            let names: Vec<&str> = registry().iter().map(|m| m.name).collect();
            let mut sorted = names.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(names, sorted);
            // the registry in code is the one source: the JSON the hub prints lists the same methods, in the same order
            let printed = methods_json();
            let listed: Vec<&str> = printed["methods"]
                .as_array()
                .expect("methods")
                .iter()
                .map(|m| m["name"].as_str().expect("a name"))
                .collect();
            assert_eq!(names, listed);
            assert!(find("job/start-task").is_some_and(|m| m.writes));
            assert!(find("job/status").is_some_and(|m| !m.writes));
            assert!(find("sandbox/global").is_none());
            let writes: Vec<&str> = registry()
                .iter()
                .filter(|m| m.writes)
                .map(|m| m.name)
                .collect();
            let mut want = vec![
                "agents/config",
                // the private text taken out of old conversations, conversations deleted and a row left the list
                "agents/conversation/clean",
                "agents/conversation/delete",
                "agents/do",
                "agents/forget",
                "agents/grants/revoke",
                // the user's rules of a project: a grant in work.db
                "agents/rules/add",
                "agents/rules/remove",
                "agents/rules/restore",
                // a past session resumed: a session starts
                "agents/history/resume",
                // a hook session joined to its agent's session: the runtime store gets a row
                // the mark of a call: the runtime store's row of the session changes
                "agents/hook-call",
                "agents/hook-session",
                "agents/huddle/start",
                "agents/kill",
                "agents/pause",
                "agents/permission",
                // a session that exited or was closed: its agent starts again
                "agents/resume",
                "agents/send",
                "agents/start",
                "agents/stop",
                "agents/wheel/give",
                "agents/wheel/take",
            ];
            want.extend(FRONT_WRITES);
            want.extend(CORE_WRITES);
            // Hrafn's: the index and the consented download change what the hub holds
            want.extend([
                "search/index",
                "search/model-download",
                "search/model-download-stop",
            ]);
            // vector packs: an export writes a file, an import writes the cache
            want.extend(["search/export", "search/import"]);
            // managing indexing (the user's): a state kept in the store, a store deleted, a pin forgotten
            want.extend([
                "search/delete",
                "search/forget-pin",
                "search/packs-reload",
                "search/pause",
                "search/extra-gpus",
                "search/bypass-deny",
                "search/resume",
                "search/stop",
            ]);
            // the user starts a service again
            want.extend(["services/restart"]);
            // the vector server: a listener, its token
            want.extend(["embed/serve-start", "embed/serve-stop", "embed/serve-token"]);
            want.extend([
                "search/saved/delete",
                "search/saved/put",
                "search/saved/share",
            ]);
            // the runners': the registry's changes
            want.extend([
                "runners/add",
                "runners/bench",
                "runners/check",
                "runners/feature",
                "runners/pause",
                "runners/remove",
                "runners/resume",
                "runners/set",
                "runners/unbench",
                "runners/upgrade",
            ]);
            // the project registry's changes
            want.extend([
                "jobs/allow",
                "jobs/force",
                "jobs/move",
                "jobs/pause",
                "jobs/priority",
                "jobs/project-add",
                "jobs/project-remove",
                "jobs/project-send",
                "jobs/resume",
            ]);
            // paragraph comments: a thread, a reply, a resolve
            want.extend(["comments/add", "comments/reply", "comments/resolve"]);
            // say's: a planning session, the proposal it writes, its end
            want.extend(["say/end", "say/revise", "say/start"]);
            // the plugins': an approval and a switch-off change what the hub may run
            want.extend(["plugins/approve", "plugins/disable"]);
            // the packs': a pack comes, is built or goes, and the lock says so
            want.extend(["packs/add", "packs/install", "packs/remove"]);
            // one hunk staged in git's index
            want.extend(["git/stage-hunk"]);
            // a model installed from a folder (its install row, and the files placed)
            want.extend(["search/model-import"]);
            // the engine of the AI text, started by a question of the user's editor
            want.extend(["search/text-engine"]);
            // a file's folds and pinned regions, as Urdr anchor records
            want.extend(["folds/save"]);
            // the Source Control view's: the index, the working tree, commits, branches, stashes and the remotes
            want.extend([
                "git/checkout",
                "git/commit",
                "git/delete-branch",
                "git/discard",
                "git/remote",
                "git/remote-stop",
                "git/stage",
                "git/stash",
                "git/undo-commit",
                "git/unstage",
            ]);
            // a revert to here: the files, the steps, the conversation and a commit; and one hunk of a record
            want.extend(["history/revert/apply", "history/revert/hunk"]);
            // the review and the undo of an agent's changes: Keep, the undo, its take-back and the running undo
            want.extend([
                "review/keep",
                "review/take-back",
                "review/undo",
                "review/unkeep",
                "undo/continue",
                "undo/seen",
                "undo/start",
                "undo/stop",
                "undo/untell",
            ]);
            // the user accepts a proposed decision: the graph store's record changes
            want.extend(["decisions/accept"]);
            // a stream forked or a project's streams opened: the stream store gets a row (and a `stream:` entity)
            want.extend(["streams/fork", "streams/open"]);
            // the project's rules forget the answers; the shelf of extensions changes what is installed
            want.extend([
                "agents/rules/forget",
                "extensions/add",
                "extensions/back",
                "extensions/install",
                "extensions/refresh",
                "extensions/remove",
                "extensions/stop",
                "extensions/update",
            ]);
            // a text removed from what the hub took of the files, a fork from here, its drop, and the text taken across or
            // redone
            want.extend([
                "history/forget-text",
                "history/fork",
                "history/fork/drop",
                "history/redo",
                "history/take",
            ]);
            want.extend(
                registry()
                    .iter()
                    .map(|m| m.name)
                    .filter(|n| n.starts_with("job/") && *n != "job/status"),
            );
            want.sort();
            assert_eq!(writes, want);
        })
        .unwrap();
    }

    /// The methods the front writes work.db for: the editor's five and the graph store's.
    const FRONT_WRITES: [&str; 20] = [
        "cards/settle",
        "messages/send",
        "messages/mark",
        "events/add",
        "review/mark",
        // the graph store's (Urdr Task 15a): the tracker scan's door
        "graph/put-parsed",
        "graph/record",
        // the store's methods for the user (Urdr Task 15b)
        "graph/revert",
        "graph/excise",
        "graph/grants",
        "graph/proposed",
        "graph/import",
        "graph/compact",
        "graph/scrub",
        "graph/settings",
        "graph/privacy",
        "tasks/write",
        "tasks/approve",
        // the settings' history (unified-settings Task 24)
        "settings/record",
        // the editor's answer to an agent's settings change (unified-settings Task 32)
        "settings/confirm",
    ];

    /// The agent core's methods that write (agent system part 1, Task 0), besides `agents/*` and `job/*`.
    const CORE_WRITES: [&str; 26] = [
        "agents/move",
        "agents/role",
        "exec/bump",
        "exec/start",
        "exec/stop",
        // a running job's move card; a waiting job's machine
        "machines/move",
        "messages/retract",
        "plans/write",
        "brief/set",
        "budget/set",
        "budget/raise",
        "records/import",
        "records/resolve",
        "records/write",
        "records/forget-root",
        "records/adopt",
        "records/claim",
        "records/release",
        "records/saved",
        // a hook's report of an outside agent's edits (work tracking §5.7)
        "records/edited",
        // the merge queue (work tracking §5.3)
        "queue/write",
        // the flake register (work tracking §5.6)
        "flakes/write",
        // memories forgotten or confirmed, a hooked file write made a record write (work tracking §5.12)
        "memory/write",
        // the user's bindings of outside agents
        "outside/bind",
        "outside/unbind",
        "work/target/set",
    ];

    /// The Lisp job runner's `coord/*` writes are gone (`coord/notify` stays), and each method a client with buffers
    /// used is marked for B1's design, none deleted.
    #[test]
    fn the_coord_seam_is_gone_and_the_emacs_era_is_marked() {
        for name in [
            "coord/job-create",
            "coord/job-set",
            "coord/task-status",
            "coord/leases",
            "coord/decide",
            "coord/agent",
            "coord/card-create",
            "coord/card-set",
            "coord/held",
            "coord/prune",
        ] {
            assert!(find(name).is_none(), "{name} is gone");
        }
        assert_eq!(
            registry()
                .iter()
                .filter(|m| m.name.starts_with("coord/"))
                .map(|m| m.name)
                .collect::<Vec<_>>(),
            ["coord/notify"]
        );
        for name in EMACS_ERA {
            let m = find(name).unwrap_or_else(|| panic!("{name} stays until B1 decides"));
            assert!(
                m.doc.starts_with(EMACS_ERA_MARK),
                "{name}'s doc says {EMACS_ERA_MARK:?}"
            );
        }
        let marked: Vec<&str> = registry()
            .iter()
            .filter(|m| m.doc.starts_with(EMACS_ERA_MARK))
            .map(|m| m.name)
            .collect();
        let mut want = EMACS_ERA.to_vec();
        want.sort();
        assert_eq!(marked, want, "no other method carries the mark");
    }

    /// What the doc of a method that served the Emacs client starts with.
    const EMACS_ERA_MARK: &str = "Emacs-era, re-decide at B1: ";

    /// The methods that served a client with buffers (the audit's section 5): kept, and marked.
    const EMACS_ERA: [&str; 16] = [
        "config/changed",
        "config/settings",
        "env/set",
        "events/add",
        "folds/load",
        "folds/save",
        "history/hunks/head",
        "pair/answer",
        "pair/closed",
        "pair/open",
        "pair/open-set",
        "pair/read-answer",
        "review/mark",
        "settings/confirm",
        "settings/explained",
        "settings/record",
    ];

    /// Every method is the hub's own: each name decodes to a `Params` variant of its own, and every variant is some
    /// method's.  The front's `serve` matches `Params` with no catch-all arm, so a variant it does not serve does not
    /// compile; together, no method can be listed without a handler.
    #[test]
    fn every_method_is_served() {
        let methods = methods_json();
        let names: Vec<&str> = methods["methods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                assert!(m.get("home").is_none(), "{m}");
                m["name"].as_str().unwrap()
            })
            .collect();
        let mut variants: Vec<&str> = names
            .iter()
            .map(|n| find(n).unwrap_or_else(|| panic!("{n}")).variant)
            .collect();
        variants.sort();
        let mut all = Params::VARIANTS.to_vec();
        all.sort();
        assert_eq!(variants, all, "one Params variant per method, and no other");
        // a variant names its method: decoding a method's params gives the variant the registry says
        for (name, params) in [
            ("ping", json!({})),
            ("env/set", json!({"env": []})),
            ("job/stop", json!({"id": "j"})),
            ("agents/list", json!({})),
            ("graph/backup", json!({})),
            ("coord/notify", json!({})),
        ] {
            let m = find(name).unwrap();
            let (p, _) = (m.decode)(&params).unwrap();
            assert_eq!(p.variant(), m.variant, "{name}");
        }
        // every method of the store is the user's alone
        assert!(
            registry()
                .iter()
                .filter(|m| m.name.starts_with("graph/") || m.name.starts_with("tasks/"))
                .all(|m| m.classes == [Class::User])
        );
        // an outside agent's bridge attaches without a proof; minting a session's socket is the user's
        assert_eq!(
            find("mcp/attach").map(|m| m.classes),
            Some(&[Class::Service][..])
        );
        assert_eq!(
            find("mcp/session").map(|m| m.classes),
            Some(&[Class::User][..])
        );
        // an event names no side that sends it: the hub sends them all
        assert!(
            methods["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e.get("from").is_none())
        );
    }

    #[test]
    fn the_docs_table_has_no_home_column() {
        let t = markdown_table();
        assert!(
            t.starts_with(
                "| Method | Class | From a program of an agent | Params | Result | Writes |\n"
            ),
            "{t}"
        );
        assert!(
            t.contains("| `cards/settle` | user | answer | `{card: natnum, choice: Text}` | `{settled: boolean}` | yes |\n"),
            "{t}"
        );
        assert!(
            t.contains(
                "| `coord/notify` | user, agent, service | free | `{}` | `boolean` | no |\n"
            ),
            "{t}"
        );
    }

    /// [D] pure (batch 12): what the hub prints (`ratatoskr methods --json` and `--markdown`) is made from the registry in
    /// code, never read from a file: the text is JSON that names every method, and the table has a row for each
    #[test]
    fn what_the_hub_prints_is_made_from_the_registry() {
        let printed: serde_json::Value = serde_json::from_str(&methods_json_text()).unwrap();
        let names: Vec<&str> = printed["methods"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["name"].as_str())
            .collect();
        assert_eq!(names.len(), registry().len());
        let table = markdown_table();
        for m in registry() {
            assert!(table.contains(&format!("| `{}` |", m.name)), "{}", m.name);
        }
    }

    /// Every row says who serves it, and the hub is the default; a row of a service says its name.
    #[test]
    fn every_row_says_who_serves_it() {
        let printed = methods_json();
        for m in printed["methods"].as_array().expect("methods") {
            let row = find(m["name"].as_str().expect("a name")).expect("a row");
            assert_eq!(m["served_by"], served_by(row), "{}", m["name"]);
        }
        let row: Method = crate::methods::method!(
            "t/elsewhere", Ping(crate::methods::Empty) -> bool,
            size: Small,
            classes: [User], writes: false, served_by: Runners,
            doc: "a row of a service",
        );
        assert_eq!(row.served_by, Some(crate::service::Service::Runners));
        assert_eq!(served_by(&row), "runners");
        assert_eq!(served_by(find("ping").expect("ping")), "hub");
    }

    /// The search's own process answers for the index. The hub answers the two that must work without that process: a read of
    /// a file as it is on disk, and the user's word on a deny list with a problem.
    #[test]
    fn the_index_process_serves_the_search_but_two_rows() {
        let of_the_search = |name: &str| name.starts_with("search/") || name.starts_with("embed/");
        for m in registry() {
            let hub =
                !of_the_search(m.name) || ["search/read", "search/bypass-deny"].contains(&m.name);
            let index = m.served_by == Some(crate::service::Service::Index);
            assert_eq!(index, !hub, "{}", m.name);
        }
    }

    #[test]
    fn classes_match_the_hand_written_matrix() {
        saman::entry(|b| {
            let text = crate::testfs::read(b, repo("test/conformance/class-matrix.json")).unwrap();
            // each row: the classes, then the word for a program of an agent
            let matrix: BTreeMap<String, Vec<String>> = serde_json::from_str(&text).unwrap();
            let ours: BTreeMap<String, Vec<String>> = registry()
                .iter()
                .map(|m| {
                    let mut c = m.classes.to_vec();
                    c.sort();
                    let mut row: Vec<String> = c.iter().map(|c| c.name().to_owned()).collect();
                    row.push(m.word().word().to_owned());
                    (m.name.to_string(), row)
                })
                .collect();
            let matrix: BTreeMap<String, Vec<String>> = matrix
                .into_iter()
                .map(|(k, mut v)| {
                    let word = v.pop();
                    v.sort_by_key(|c| ["user", "agent", "service"].iter().position(|n| n == c));
                    v.extend(word);
                    (k, v)
                })
                .collect();
            assert_eq!(ours, matrix);
        })
        .unwrap();
    }

    #[test]
    fn each_row_says_its_word_for_a_program_of_an_agent() {
        let none: Vec<&str> = registry()
            .iter()
            .filter(|m| m.from_program.is_none())
            .map(|m| m.name)
            .collect();
        assert_eq!(none, Vec::<&str>::new());
        let row = Method {
            from_program: None,
            ..*find("ping").unwrap()
        };
        assert_eq!(row.word(), FromProgram::Never);
    }

    /// The acts that only the user does and that have no place in the editor. The hub only counts them for a program
    /// of an agent, so the list only gets shorter: a new row of this kind names its place.
    #[test]
    fn the_rows_with_no_place_only_get_fewer() {
        saman::entry(|b| {
            let listed = crate::testfs::read(b, repo("test/conformance/no-place.txt")).unwrap();
            let listed: Vec<&str> = listed.lines().collect();
            let without: Vec<&str> = registry()
                .iter()
                .filter(|m| matches!(m.word(), FromProgram::Never | FromProgram::Answer))
                .filter(|m| m.place.is_none())
                .map(|m| m.name)
                .collect();
            assert_eq!(without, listed);
        })
        .unwrap();
    }

    fn required(schema: &Value) -> Vec<String> {
        schema
            .get("required")
            .and_then(Value::as_array)
            .map(|r| {
                r.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn every_method_with_required_params_refuses_empty() {
        let mut with = 0;
        // how many refuse `{}` follows from each method's declared required params, not from a number written here
        let mut expected = 0;
        for m in registry() {
            let schema = (m.params)().to_value();
            let req = required(&schema);
            if [
                "agents/presence/subscribe",
                "debug/heap",
                "graph/revert",
                "graph/grants",
                "graph/proposed",
                "graph/settings",
                "plans/write",
                "queue/write",
                "flakes/write",
                "memory/write",
                "memory/read",
                "reports/get",
            ]
            .contains(&m.name)
            {
                // one of several keys, none required on its own: its check refuses `{}`
                assert!((m.decode)(&json!({})).is_err());
                continue;
            }
            expected += usize::from(!req.is_empty());
            match (m.decode)(&json!({})) {
                Ok(_) => assert!(req.is_empty(), "{} took {{}} but needs {req:?}", m.name),
                Err(e) => {
                    with += 1;
                    assert!(!req.is_empty(), "{} refused {{}}: {e:?}", m.name);
                    assert_eq!(e.code, ErrorCode::InvalidParams, "{}", m.name);
                    let path = e.path.unwrap_or_default();
                    assert!(
                        req.contains(&path),
                        "{}: path {path:?} is not one of {req:?}",
                        m.name
                    );
                }
            }
        }
        assert_eq!(with, expected);
        assert!(
            with > 0,
            "no method refused {{}}: the schema read found no required params"
        );
    }

    #[test]
    fn empty_lists_encode_as_arrays() {
        let m = find("job/stop").unwrap();
        let out =
            (m.check_result)(&json!({"id": "j1", "title": null, "status": "running"})).unwrap();
        assert_eq!(out["cards"], json!([]));
        assert_eq!(out["tasks"], json!([]));
        assert_eq!(
            out.get("title"),
            None,
            "an absent optional value is left out"
        );
        let s = serde_json::to_string(&out).unwrap();
        assert!(s.contains("\"cards\":[]"), "{s}");
    }

    #[test]
    fn a_null_list_in_a_result_becomes_empty() {
        let m = find("job/status").unwrap();
        assert_eq!(
            (m.check_result)(&json!({"jobs": null})).unwrap(),
            json!({"jobs": []})
        );
        let one = (m.check_result)(&json!({"id": "j", "cards": null})).unwrap();
        assert_eq!(one["cards"], json!([]));
        let e = (m.check_result)(&json!({"id": "j", "extra": 1})).unwrap_err();
        assert!(e.message.contains("extra"), "{e:?}");
        let m = find("agents/list").unwrap();
        assert_eq!(
            (m.check_result)(&json!({"sessions": [{"id": "s", "queue": null, "status": "busy"}]}))
                .unwrap(),
            json!({"sessions": [{"id": "s", "queue": [], "permissions": [], "reviews": [], "commands": [], "status": "busy"}]})
        );
    }

    #[test]
    fn a_result_key_the_registry_does_not_know_is_an_error_with_its_path() {
        let m = find("agents/get").unwrap();
        let e = (m.check_result)(
            &json!({"session": {"id": "s", "colour": "red"}, "entries": [], "seq": 1}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Internal);
        assert_eq!(e.path.as_deref(), Some("session.colour"), "{e:?}");
        let e = (m.check_result)(&json!({"session": {"id": "s", "status": "dancing"}, "seq": 1}))
            .unwrap_err();
        assert_eq!(e.path.as_deref(), Some("session.status"), "{e:?}");
    }

    /// Every schema an object or list of `s` holds, walked: `true`/`{}` (or annotations only) is unconstrained.
    fn unconstrained(s: &Value, at: &str, out: &mut Vec<String>) {
        const NOTES: [&str; 8] = [
            "description",
            "title",
            "default",
            "examples",
            "$comment",
            "deprecated",
            "readOnly",
            "writeOnly",
        ];
        match s {
            Value::Bool(true) => out.push(at.to_string()),
            Value::Object(o) => {
                if o.keys().all(|k| NOTES.contains(&k.as_str())) {
                    out.push(at.to_string());
                }
                for k in [
                    "items",
                    "additionalProperties",
                    "propertyNames",
                    "not",
                    "contains",
                ] {
                    if let Some(sub) = o.get(k) {
                        unconstrained(sub, &format!("{at}/{k}"), out);
                    }
                }
                for k in ["prefixItems", "anyOf", "oneOf", "allOf"] {
                    for (i, sub) in o
                        .get(k)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        unconstrained(sub, &format!("{at}/{k}/{i}"), out);
                    }
                }
                for k in ["properties", "$defs"] {
                    for (name, sub) in o.get(k).and_then(Value::as_object).into_iter().flatten() {
                        unconstrained(sub, &format!("{at}/{k}/{name}"), out);
                    }
                }
            }
            _ => {}
        }
    }

    #[test]
    fn no_any_in_params() {
        let mut found = Vec::new();
        for m in registry() {
            unconstrained(&(m.params)().to_value(), m.name, &mut found);
        }
        assert!(found.is_empty(), "unconstrained params: {found:?}");
        // the walk finds what it looks for: a result may hold `any` (Entry's ACP rest, a job's tasks)
        let mut results = Vec::new();
        unconstrained(
            &(find("agents/get").unwrap().result)().to_value(),
            "agents/get",
            &mut results,
        );
        assert!(!results.is_empty());
    }

    #[test]
    fn credential_names_are_refused() {
        use crate::methods::hub::refused_env_name;
        for name in [
            "OPENAI_API_KEY",
            "gh_token",
            "DB_Password",
            "MY_SECRET",
            "AWS_CREDENTIALS",
        ] {
            assert!(refused_env_name(name), "{name}");
        }
        for name in ["PLAYWRIGHT_MCP_CDP_ENDPOINT", "PATH", "LANG"] {
            assert!(!refused_env_name(name), "{name}");
        }
    }

    // a runner opt-in names its project: a call without one is `invalid-params` at `project`
    #[test]
    fn an_opt_in_needs_the_project_parameter() {
        let m = find("runners/feature").unwrap();
        assert!(
            (m.decode)(&json!({"name": "desk", "feature": "kvm", "project": "p", "on": true}))
                .is_ok()
        );
        let e = (m.decode)(&json!({"name": "desk", "feature": "kvm", "on": true}))
            .err()
            .expect("a call without a project is refused");
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert_eq!(e.path.as_deref(), Some("project"));
    }

    // `host` (and every allow class) is the user's alone: no agent or service connection may allow or read a list
    #[test]
    fn an_agent_cannot_allow_host() {
        let m = find("jobs/allow").unwrap();
        assert!(m.allows(Class::User));
        assert!(!m.allows(Class::Agent) && !m.allows(Class::Service));
        assert!(
            (m.decode)(&json!({"project": "p1", "class": "host", "value": "make-docs"})).is_ok()
        );
        // a read needs no value; an unknown member is refused
        assert!((m.decode)(&json!({"project": "p1", "class": "image"})).is_ok());
        assert!((m.decode)(&json!({"project": "p1", "class": "host", "bogus": 1})).is_err());
    }

    #[test]
    fn agents_start_takes_module_env() {
        let m = find("agents/start").unwrap();
        let (p, _) = (m.decode)(
            &json!({"profile": "p", "env": [{"name": "PLAYWRIGHT_MCP_CDP_ENDPOINT", "value": "u"}]}),
        )
        .unwrap();
        assert_eq!(
            p.to_value(),
            json!({"profile": "p", "env": [{"name": "PLAYWRIGHT_MCP_CDP_ENDPOINT", "value": "u"}]})
        );
        let nine: Vec<Value> = (0..9)
            .map(|i| json!({"name": format!("A{i}"), "value": "x"}))
            .collect();
        let e = (m.decode)(&json!({"profile": "p", "env": nine}))
            .err()
            .unwrap();
        assert_eq!(e.path.as_deref(), Some("env"), "{e:?}");
    }

    #[test]
    fn params_reencode_without_absent_values() {
        let m = find("agents/start").unwrap();
        let (p, ignored) =
            (m.decode)(&json!({"profile": "p", "cwd": null, "task": "T#1", "x": 1})).unwrap();
        assert_eq!(ignored, ["x"]);
        assert!(matches!(p, Params::AgentsStart(_)));
        assert_eq!(p.to_value(), json!({"profile": "p", "task": "T#1"}));
    }

    #[test]
    fn a_wrong_type_has_its_path() {
        let refusal = |m: &str, v: Value| (find(m).unwrap().decode)(&v).err().unwrap();
        let e = refusal("env/set", json!({"env": [{"name": "A", "value": 7}]}));
        assert_eq!(e.path.as_deref(), Some("env[0].value"));
        let e = refusal("env/set", json!({"env": [{"name": "A"}]}));
        assert_eq!(e.path.as_deref(), Some("env[0].value"), "{e:?}");
        let e = refusal(
            "gateway/register",
            json!({"chain": [], "openrouter": {"zdr": true, "mystery": 1}}),
        );
        assert_eq!(e.path.as_deref(), Some("openrouter.mystery"), "{e:?}");
    }

    #[test]
    fn the_table_spells_out_params() {
        let t = markdown_table();
        assert!(
            t.contains("| `ping` | user, agent, service | free | `{}` | `{pid: natnum}` | no |\n"),
            "{t}"
        );
        assert!(
            t.contains("| `job/stop` | user | never | `{id: Id}` | `JobSummary` | yes |\n"),
            "{t}"
        );
        assert!(
            t.contains("`{env: [{name: EnvName, value: string}]}`"),
            "{t}"
        );
    }

    /// [14a] a too-large error names the params that ask for less, read from the method's own params
    #[test]
    fn narrowing_params_are_the_methods_own() {
        assert_eq!(narrowing_params("jobs/peaks"), ["limit", "cursor"]);
        let log = narrowing_params("exec/log");
        for p in ["from", "n", "tail_bytes", "at", "max_bytes"] {
            assert!(log.iter().any(|l| l == p), "{p} in {log:?}");
        }
        assert!(narrowing_params("ping").is_empty());
        assert!(narrowing_params("no/such").is_empty());
    }
}
