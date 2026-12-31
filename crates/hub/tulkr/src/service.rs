//! The language servers of the hub (docs/develop/hub.md, "Language servers"): what refuses a server, how it starts,
//! and how a question is asked of it. The core names no server: all that a server is comes from its pack's entry.

use crate::answers::{self, Columns, Over};
use crate::client::{Client, Limits, Owner, section};
use crate::host::{Host, Texts};
use crate::notices::Notice;
use crate::ready::Rule;
use crate::server::actor::{Boxed, Running, World};
use crate::server::memory;
use crate::server::spawn::{self, Scope, Start};
use crate::server::state::{Event, Off, Phase, Refusal, Settings};
use crate::server::table::{Handle, Place, ServerAt, Table};
use crate::turn::{Caller, Turn, Turns};
use crate::view::{self, Doc, Kind};
use hattr::servers::Servers;
use serde_json::{Map, Value, json};
use skald::builtin::Languages;
use skald::manifest::{Ready, Server};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use straumr::Delta;

/// The bus store of the servers: an entry ([`entry_of`]) for each.
pub const STORE: &str = "servers";
/// The bus store of what servers say by themselves about files of the disk.
pub const DIAGNOSTICS: &str = "diagnostics";

// fixed: the window that `servers.restarts` counts in, as its documentation says
const RESTART_WINDOW_MS: u64 = 10 * 60 * 1000;

/// What changes of the problems in this time are said together: a server can send reports without end.
const SAY_AFTER: Duration = Duration::from_millis(200);
// fixed: protocol — how long a server has between `exit` and the kill
const STOP_DEADLINE_MS: u64 = 5_000;
// fixed: the cap of each list of an answer, as the wire's types declare it
const LIST_MAX: usize = 256;
// fixed: the most bytes of a new name; a longer one is no name
const NAME_MAX: usize = 256;
// fixed: protocol — JSON-RPC's "method not found"
const NOT_SERVED: i64 = -32601;
const NOT_HERE: &str = "This place cannot be renamed.";

/// What a question that a newer one replaced ends with.
pub const REPLACED: &str = "a newer question replaced this one";

fn replaced() -> villa::Error {
    villa::Error::cancelled(REPLACED)
}

/// What a question asks. Lines count from 0, columns are bytes of UTF-8.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Definition(At),
    References {
        at: At,
        declaration: bool,
    },
    Hover(At),
    Completion(At),
    Resolve(Value),
    Signature(At),
    Diagnostics,
    Format {
        tab_size: u64,
        spaces: bool,
    },
    Actions {
        from: At,
        to: At,
    },
    /// The server's actions of one kind over the whole file (`source.organizeImports`).
    Source(String),
    /// Without a name: whether the thing at the place can be renamed, and its name.
    Rename {
        at: At,
        name: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct At {
    pub line: u64,
    pub column: u64,
}

#[derive(Clone, Debug)]
pub struct Ask {
    pub root: PathBuf,
    /// The file that the question is about.
    pub path: PathBuf,
    /// The connection that asks: its holds, and the person whose unsaved text it sees.
    pub conn: u64,
    pub caller: Caller,
    pub kind: Kind,
    pub what: What,
    /// The texts that lie over the disk for this caller, when the hub does not hold them for its connection: an
    /// agent's overlay.
    pub over: Option<Arc<BTreeMap<PathBuf, String>>>,
}

/// The entry of a server in the store [`STORE`].
pub fn entry_of(key: &ServerAt) -> String {
    format!("{}\u{1f}{}", key.root.display(), key.server)
}

/// The language of PATH: the name of the pack whose files it is.
pub fn language_of<'a>(languages: &'a Languages, path: &Path) -> Option<&'a str> {
    let name = path.file_name()?.to_str()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    languages.manifests().iter().find_map(|m| {
        let is =
            m.files.extensions.iter().any(|e| e == ext) || m.files.names.iter().any(|f| f == name);
        is.then_some(m.pack.as_str())
    })
}

/// The server that answers for LANGUAGE, from the first pack that names one.
pub fn server_for<'a>(languages: &'a Languages, language: &str) -> Option<&'a Server> {
    languages
        .manifests()
        .iter()
        .flat_map(|m| &m.servers)
        .find(|s| s.languages.iter().any(|l| l == language))
}

/// The server ID, and the pack that names it.
pub fn server<'a>(languages: &'a Languages, id: &str) -> Option<(&'a str, &'a Server)> {
    languages
        .manifests()
        .iter()
        .flat_map(|m| m.servers.iter().map(|s| (m.pack.as_str(), s)))
        .find(|(_, s)| s.id == id)
}

/// The settings `servers.*` as they are now.
pub fn settings_of<H: Host>(host: &H) -> Servers {
    let reads = host.reads();
    let mut servers = Servers::default();
    for name in [
        "servers.here",
        "servers.idle-stop",
        "servers.restarts",
        "servers.wait",
        "servers.each",
        "servers.project-code",
    ] {
        let read = reads
            .read(name)
            .map_err(|e| e.to_string())
            .and_then(|v| hattr::servers::set(name, &v, &mut servers).map_err(|e| e.to_string()));
        if let Err(e) = read {
            tracing::warn!("{name}: {e}");
        }
    }
    servers
}

/// OVER put on BASE: a table merges with a table, anything else replaces.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over,
    }
}

/// `{folder}` in the strings of V is the server's own folder.
fn put_folder(v: &mut Value, folder: &str) {
    match v {
        Value::String(s) if s.contains("{folder}") => *s = s.replace("{folder}", folder),
        Value::Array(all) => all.iter_mut().for_each(|v| put_folder(v, folder)),
        Value::Object(all) => all.values_mut().for_each(|v| put_folder(v, folder)),
        _ => {}
    }
}

/// The server's settings, with those of the project's code when the user allows it.
fn configuration(entry: &Server, project_code: bool, folder: &str) -> Value {
    let table = |t| serde_json::to_value(t).unwrap_or_else(|_| Value::Object(Map::new()));
    let mut settings = table(&entry.settings);
    if project_code {
        merge(&mut settings, table(&entry.settings_with_project_code));
    }
    put_folder(&mut settings, folder);
    settings
}

/// The parameters of `initialize` for a server of ROOT.
fn initialize(entry: &Server, root: &Path, settings: &Value) -> Value {
    let uri = answers::uri_of(root);
    let mut capabilities = json!({
        "general": {"positionEncodings": ["utf-8", "utf-16"]},
        "textDocument": {
            "synchronization": {},
            "definition": {"linkSupport": true},
            "references": {},
            "hover": {"contentFormat": ["markdown", "plaintext"]},
            "completion": {"completionItem": {"snippetSupport": true}},
            "signatureHelp": {},
            "diagnostic": {},
            "publishDiagnostics": {"versionSupport": true},
            "formatting": {},
            "rename": {"prepareSupport": true},
            "codeAction": {"codeActionLiteralSupport": {
                "codeActionKind": {"valueSet": ["quickfix", "refactor", "source"]},
            }},
        },
        "workspace": {"configuration": true, "workspaceFolders": true},
        "window": {"workDoneProgress": true},
    });
    if let Ok(over) = serde_json::to_value(&entry.initialize.capabilities) {
        merge(&mut capabilities, over);
    }
    let options = entry
        .initialize
        .options_from
        .as_deref()
        .map(|key| section(settings, Some(key)));
    json!({
        "processId": null,
        "rootUri": uri,
        "workspaceFolders": [{"uri": uri, "name": root.file_name().map(|n| n.to_string_lossy())}],
        "capabilities": capabilities,
        "initializationOptions": options,
    })
}

/// The folders of the home folder that the pack says the server reads.
fn caches(entry: &Server, home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home else { return Vec::new() };
    entry
        .read
        .iter()
        .filter_map(|p| p.strip_prefix("~/"))
        .map(|p| home.join(p))
        .collect()
}

/// The ready rule of the pack's entry.
fn rule(ready: Option<&Ready>) -> Rule {
    let json = |v: &[toml::Value]| {
        v.iter()
            .filter_map(|v| serde_json::to_value(v).ok())
            .collect::<Vec<Value>>()
    };
    match ready {
        None | Some(Ready::Initialized) => Rule::Initialized,
        Some(Ready::Progress) => Rule::Progress,
        Some(Ready::Notification {
            method,
            field,
            values,
            failed_field,
            failed_values,
        }) => Rule::Notification {
            method: method.clone(),
            field: field.clone(),
            ready: json(values),
            failed: failed_field
                .clone()
                .map(|field| (field, json(failed_values))),
        },
    }
}

/// The request of WHAT about PATH: its method and parameters.
fn request_of(what: &What, path: &Path, over: &Over) -> villa::Result<(&'static str, Value)> {
    let document = json!({"uri": answers::uri_of(path)});
    let position = |at: At| {
        over.position(path, at.line, at.column)
            .ok_or_else(|| villa::Error::invalid("the file has no such line"))
    };
    let at = |at: At| -> villa::Result<Value> {
        Ok(json!({"textDocument": document, "position": position(at)?}))
    };
    Ok(match what {
        What::Definition(p) => ("textDocument/definition", at(*p)?),
        What::References { at: p, declaration } => {
            let mut params = at(*p)?;
            params["context"] = json!({"includeDeclaration": declaration});
            ("textDocument/references", params)
        }
        What::Hover(p) => ("textDocument/hover", at(*p)?),
        What::Completion(p) => ("textDocument/completion", at(*p)?),
        What::Resolve(item) => ("completionItem/resolve", item.clone()),
        What::Signature(p) => ("textDocument/signatureHelp", at(*p)?),
        What::Diagnostics => ("textDocument/diagnostic", json!({"textDocument": document})),
        What::Format { tab_size, spaces } => (
            "textDocument/formatting",
            json!({
                "textDocument": document,
                "options": {"tabSize": tab_size, "insertSpaces": spaces},
            }),
        ),
        // the first request of a rename: the rename itself comes after the server has said that there is one
        What::Rename { at: p, .. } => ("textDocument/prepareRename", at(*p)?),
        What::Source(kind) => (
            "textDocument/codeAction",
            json!({
                "textDocument": document,
                // a server takes a place behind the end as the end
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": i32::MAX, "character": 0},
                },
                "context": {"diagnostics": [], "only": [kind]},
            }),
        ),
        What::Actions { from, to } => (
            "textDocument/codeAction",
            json!({
                "textDocument": document,
                "range": {"start": position(*from)?, "end": position(*to)?},
                "context": {"diagnostics": []},
            }),
        ),
    })
}

/// The server's RESULT of WHAT about PATH in our types.
fn answer_of(what: &What, path: &Path, result: &Value, over: &Over) -> villa::Result<Value> {
    Ok(match what {
        What::Definition(_) | What::References { .. } => {
            json!({"places": answers::places(result, over)})
        }
        What::Hover(_) => json!({"text": answers::hover(result)}),
        What::Completion(at) => {
            let typed = typed_before(path, *at, over);
            let indent = over.indent(path, at.line);
            let (items, incomplete) = answers::completions(result, path, over, &typed, &indent);
            json!({"items": items, "incomplete": incomplete})
        }
        What::Resolve(_) => {
            let (items, _) = answers::completions(&json!([result]), path, over, "", "");
            json!({"items": items})
        }
        What::Signature(_) => answers::signature(result),
        What::Diagnostics => {
            json!({"problems": answers::problems(&result["items"], path, over)})
        }
        What::Format { .. } => {
            json!({"edits": answers::edits(result, path, over).map_err(|e| no_format(&e.to_string()))?})
        }
        What::Actions { .. } | What::Source(_) => {
            json!({"actions": answers::actions(result, over)})
        }
        What::Rename { name: None, .. } => {
            let range = if result["range"].is_null() {
                result
            } else {
                &result["range"]
            };
            let places: Vec<_> = over.range(path.to_path_buf(), range).into_iter().collect();
            json!({"places": places, "text": result["placeholder"].as_str()})
        }
        What::Rename { name: Some(_), .. } => {
            let edits = answers::changes(result, over).map_err(|e| {
                match answers::unread_of(result, over) {
                    Some(p) => no_rename(&format!("{}: it is outside the project", p.display())),
                    None => no_rename(&e.to_string()),
                }
            })?;
            let paths: BTreeSet<&Path> = edits.iter().map(|e| e.place.path.as_path()).collect();
            let versions = paths.into_iter().map(|p| {
                let text = (over.text)(p)
                    .ok_or_else(|| no_rename(&format!("{} cannot be read", p.display())))?;
                Ok(json!({"path": p, "mark": eitri::text_mark(&text)}))
            });
            let versions = versions.collect::<villa::Result<Vec<Value>>>()?;
            json!({"edits": edits, "versions": versions})
        }
    })
}

/// The letters of the word of PATH that stand before AT.
fn typed_before(path: &Path, at: At, over: &Over) -> String {
    let text = (over.text)(path).unwrap_or_default();
    let line = usize::try_from(at.line)
        .ok()
        .and_then(|i| text.split('\n').nth(i))
        .unwrap_or_default();
    let before = usize::try_from(at.column)
        .ok()
        .and_then(|c| line.get(..c))
        .unwrap_or_default();
    let word = before
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_');
    let mut word: Vec<char> = word.collect();
    word.reverse();
    word.into_iter().collect()
}

fn no_format(why: &str) -> villa::Error {
    villa::Error::refused(format!("The format is not applied: {why}."))
}

/// Whether a question starts a server and does not wait for it: a list of completions comes while the user types, and
/// an agent's reads and `tx check` wait for no server that loads.
fn waits_not(what: &What, caller: Caller, kind: Kind) -> bool {
    matches!(what, What::Completion(_))
        || (caller == Caller::Agent && (kind == Kind::Reads || matches!(what, What::Diagnostics)))
}

/// Why the change of the file SHOWN is refused; none: it may be written. An agent does not learn the name of a file
/// that the user keeps out.
fn unwritable_why(
    caller: Caller,
    private: bool,
    other: Option<String>,
    shown: &Path,
) -> Option<String> {
    if caller == Caller::Agent && private {
        return Some("it changes a file that is kept out".to_owned());
    }
    let why = private
        .then(|| "the file is kept out".to_owned())
        .or(other)?;
    Some(format!("{}: {why}", shown.display()))
}

fn no_rename(why: &str) -> villa::Error {
    villa::Error::refused(format!("The rename is not done: {why}."))
}

/// A list of edits with one of a file of DENIED is taken out whole: a format fails, an action says why it has none.
fn refuse_denied(answer: &mut Value, denied: &[PathBuf]) -> villa::Result<()> {
    let has_denied = |edits: &Value| {
        let mut found = false;
        each_path(edits, &mut |p| found |= denied.iter().any(|d| d == p));
        found
    };
    if answer.get("edits").is_some_and(&has_denied) {
        return Err(no_format("the file is kept out"));
    }
    for item in answer
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if has_denied(&item["edits"]) {
            item["edits"] = json!([]);
        }
    }
    for action in answer
        .get_mut("actions")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if has_denied(&action["edits"]) {
            action["edits"] = json!([]);
            action["refused"] = json!("it changes a file that is kept out");
        }
    }
    Ok(())
}

/// What the service holds of one server besides its state.
#[derive(Default)]
struct Held {
    /// How it counts columns, from its answer to `initialize`.
    columns: Columns,
    /// Whether it answers a question about the problems of a file. One that does not sends them by itself.
    pulls: bool,
    /// The documents it has, and the connection that has them.
    documents: (usize, BTreeMap<PathBuf, Doc>),
    /// What the files that make the server read the project again said when the server last heard of them.
    reload: Option<u64>,
    /// The documents whose text of now the server reported on by itself, and whether the report can be of no other
    /// text: it named the version, or the text never changed. A report with no version can be one that was on its way
    /// when the text changed.
    reported: BTreeMap<PathBuf, bool>,
    turns: Turns,
}

struct Live<H: Host> {
    host: Arc<H>,
    held: Mutex<HashMap<ServerAt, Held>>,
    /// The peak memory that this hub saw of each server id, in MiB.
    seen: Mutex<HashMap<String, u64>>,
    /// The scope of the newest run of each server.
    units: Mutex<HashMap<ServerAt, String>>,
    runs: AtomicU64,
    /// What the servers said by themselves, by the entry of the store [`DIAGNOSTICS`].
    problems: Mutex<BTreeMap<String, Value>>,
    /// The entries of [`DIAGNOSTICS`] that changed and that no window heard of.
    unsaid: Mutex<BTreeSet<String>>,
    news: Arc<tokio::sync::Notify>,
    /// The server of a test, in place of the program.
    #[cfg(test)]
    stand_in: Mutex<Option<Box<dyn Fn() -> Running + Send>>>,
    /// The owners of the two bus stores.
    servers: straumr::Volatile,
    diagnostics: straumr::Volatile,
}

impl<H: Host> Live<H> {
    /// The server of KEY and the pack that names it, as the languages have them now.
    fn entry_for(&self, key: &ServerAt) -> Option<(String, Server)> {
        server(&self.host.languages(), &key.server)
            .map(|(pack, server)| (pack.to_owned(), server.clone()))
    }

    /// What the server needs now, in MiB.
    fn need(&self, key: &ServerAt, servers: &Servers, total: u64) -> u64 {
        memory::need(
            servers.each.get(&key.server).and_then(|e| e.memory),
            saman::lock(&self.seen).get(&key.server).copied(),
            self.entry_for(key).and_then(|(_, s)| s.memory),
            total,
        )
    }

    fn project_code(servers: &Servers, root: &Path) -> bool {
        servers.project_code.iter().any(|p| Path::new(p) == root)
    }

    async fn refused(&self, key: &ServerAt) -> Option<Refusal> {
        let servers = settings_of(&*self.host);
        if !servers.here {
            return Some(Refusal::NotAllowedHere);
        }
        let each = servers.each.get(&key.server).cloned().unwrap_or_default();
        if !each.on {
            return Some(Refusal::TurnedOff);
        }
        let Some((pack, entry)) = self.entry_for(key) else {
            return Some(Refusal::NoServer);
        };
        // no pack installs a server yet: the user names the program. A program of `PATH` never starts by itself.
        if each.command.is_empty() {
            return Some(Refusal::NotInstalled {
                pack: pack.to_string(),
                server: key.server.clone(),
            });
        }
        match self.host.refusals(vec![key.root.clone()]).await {
            Err(e) => {
                return Some(Refusal::DenyListBroken { why: e.to_string() });
            }
            Ok(refusals) => {
                if let Some(why) = refusals.into_iter().flatten().next() {
                    return Some(Refusal::Failed { why });
                }
            }
        }
        if !self.host.trusted(&key.root).await {
            return Some(Refusal::NotTrusted);
        }
        if entry.needs_project_code && !Self::project_code(&servers, &key.root) {
            return Some(Refusal::NeedsProjectCode);
        }
        None
    }

    async fn started(&self, key: &ServerAt) -> Result<Running, Refusal> {
        let failed = |why: String| Refusal::Failed { why };
        if let Some(refusal) = self.refused(key).await {
            return Err(refusal);
        }
        let servers = settings_of(&*self.host);
        let (_, entry) = self.entry_for(key).ok_or(Refusal::NoServer)?;
        let command = servers
            .each
            .get(&key.server)
            .map(|e| e.command.clone())
            .unwrap_or_default();
        let room = self.host.memory().await;
        let need = self.need(key, &servers, room.total);
        if need > room.free {
            return Err(Refusal::NoRoom {
                need,
                free: room.free,
            });
        }
        let sandboxing = self
            .host
            .sandbox()
            .await
            .map_err(|why| Refusal::NoSandbox { why })?;
        let own = self
            .host
            .server_dir(&key.root, &key.server)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let hidden = spawn::hidden(&*self.host, &key.root)
            .await
            .map_err(|e| Refusal::DenyListBroken { why: e.to_string() })?;
        let start = Start {
            command,
            root: key.root.clone(),
            own: own.clone(),
            caches: caches(&entry, self.host.home().as_deref()),
            hidden,
        };
        let (spec, status, runner) = crate::clock::blocking(move |b| {
            let (spec, status) = spawn::invocation(b, &sandboxing, &start)?;
            // macOS has no scopes: there the need must fit, and there is no hard limit
            let runner = cfg!(target_os = "linux")
                .then(|| draugr::places::trusted_program(b, "systemd-run"))
                .transpose()
                .map_err(|e| villa::Error::unavailable(e.to_string()))?;
            villa::Result::Ok((spec, status, runner))
        })
        .await
        .and_then(|made| made)
        .map_err(|e| failed(e.to_string()))?;
        let scope = runner.map(|runner| Scope {
            runner,
            unit: format!(
                "drgnx-server-{}-{}",
                std::process::id(),
                self.runs.fetch_add(1, Ordering::Relaxed)
            ),
            limit: memory::limit(need, room.total),
        });
        if let Some(scope) = &scope {
            saman::lock(&self.units).insert(key.clone(), scope.unit.clone());
        }
        let process = spawn::run(spec, scope, status)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let project_code = Self::project_code(&servers, &key.root);
        let settings = configuration(&entry, project_code, &own.display().to_string());
        let initialize = initialize(&entry, &key.root, &settings);
        Ok(Running {
            reader: process.reader,
            writer: process.writer,
            owner: Owner {
                rule: rule(entry.ready.as_ref()),
                settings: Box::new(move |_, wanted| section(&settings, wanted)),
                limits: Limits::default(),
            },
            initialize,
            control: process.control,
            events: process.events,
        })
    }

    /// What a server said of a file is no longer so.
    fn forget(&self, entry: &str) {
        if saman::lock(&self.problems).remove(entry).is_some() {
            self.changed(DIAGNOSTICS, entry.to_owned());
        }
    }

    /// What the server of KEY said is of texts that it no longer has.
    fn forget_server(&self, key: &ServerAt) {
        let prefix = diagnostic_entry(key, Path::new(""));
        let of_it: Vec<String> = saman::lock(&self.problems)
            .keys()
            .filter(|entry| entry.starts_with(&prefix))
            .cloned()
            .collect();
        for entry in of_it {
            self.forget(&entry);
        }
    }

    /// The entry ENTRY of the store STORE changed.
    fn changed(&self, store: &str, entry: String) {
        if store == STORE {
            let ids = BTreeSet::from([entry]);
            self.servers.transition(Delta::Servers { ids });
        } else {
            saman::lock(&self.unsaid).insert(entry);
            self.news.notify_one();
        }
    }
}

impl<H: Host> Drop for Live<H> {
    fn drop(&mut self) {
        // the task that says the problems ends
        self.news.notify_one();
    }
}

/// Says the changed problems of LIVE, at most once in [`SAY_AFTER`].
async fn say<H: Host>(live: std::sync::Weak<Live<H>>, news: Arc<tokio::sync::Notify>) {
    loop {
        news.notified().await;
        // timer: deadline — the changes of this time go together: no event says that a stream of reports has ended
        crate::clock::sleep(SAY_AFTER).await;
        let Some(live) = live.upgrade() else { return };
        let ids = std::mem::take(&mut *saman::lock(&live.unsaid));
        if !ids.is_empty() {
            live.diagnostics.transition(Delta::Diagnostics { ids });
        }
    }
}

/// Puts the problems PUSHED, which a server sent by itself, after those of ANSWER; one that is in both is there once.
/// How many the server sent.
fn join_pushed(answer: &mut Value, pushed: &[Value]) -> usize {
    // the two can name their source otherwise
    let same = |a: &Value, b: &Value| {
        [
            "line",
            "column",
            "end_line",
            "end_column",
            "severity",
            "message",
        ]
        .iter()
        .all(|k| a[*k] == b[*k])
    };
    if let Some(problems) = answer["problems"].as_array_mut() {
        let answered = problems.len();
        for p in pushed {
            if !problems[..answered].iter().any(|q| same(p, q)) {
                problems.push(p.clone());
            }
        }
    }
    pushed.len()
}

impl<H: Host> World for Live<H> {
    fn refusal<'a>(&'a self, key: &'a ServerAt) -> Boxed<'a, Option<Refusal>> {
        Box::pin(self.refused(key))
    }

    fn settings(&self) -> Settings {
        let servers = settings_of(&*self.host);
        Settings {
            idle_ms: servers.idle_stop.saturating_mul(60_000),
            restarts: u32::try_from(servers.restarts).unwrap_or(u32::MAX),
            window_ms: RESTART_WINDOW_MS,
            stop_deadline_ms: STOP_DEADLINE_MS,
        }
    }

    fn start<'a>(&'a self, key: &'a ServerAt) -> Boxed<'a, Result<Running, Refusal>> {
        #[cfg(test)]
        if let Some(make) = saman::lock(&self.stand_in).as_ref() {
            let running = make();
            return Box::pin(async move { Ok(running) });
        }
        // a test hub: what refuses a server holds, only the program is not started
        #[cfg(feature = "test-hooks")]
        if let Some(file) = stig::var(crate::stand_in::VAR) {
            return Box::pin(async move {
                if let Some(refusal) = self.refused(key).await {
                    return Err(refusal);
                }
                let failed = |why| Refusal::Failed { why };
                crate::stand_in::from_file(file).await.map_err(failed)
            });
        }
        Box::pin(self.started(key))
    }

    fn initialized(&self, key: &ServerAt, result: &Value) {
        let columns = match result["capabilities"]["positionEncoding"].as_str() {
            Some("utf-8") => Columns::Utf8,
            _ => Columns::Utf16,
        };
        let provider = &result["capabilities"]["diagnosticProvider"];
        let mut held = saman::lock(&self.held);
        let held = held.entry(key.clone()).or_default();
        held.columns = columns;
        held.pulls = !provider.is_null() && provider != &Value::Bool(false);
    }

    fn notice(&self, key: &ServerAt, notice: Notice) {
        if notice.method != "textDocument/publishDiagnostics" {
            return;
        }
        let Some(path) = notice.params["uri"].as_str().and_then(answers::path_of) else {
            return;
        };
        let (columns, document) = {
            let held = saman::lock(&self.held);
            let Some(held) = held.get(key) else { return };
            (held.columns, held.documents.1.get(&path).cloned())
        };
        // kept only for the text that the server has: a report that names another version is of another text, and one
        // that names none is of the newest that was sent
        let version = &notice.params["version"];
        let Some(document) = document.filter(|d| version.is_null() || *version == json!(d.version))
        else {
            return;
        };
        let text = |_: &Path| Some(document.text.clone());
        let over = Over {
            columns,
            text: &text,
        };
        let problems = answers::problems(&notice.params["diagnostics"], &path, &over);
        let entry = diagnostic_entry(key, &path);
        let changed = {
            // held until the report is kept: a new text takes it away only after it is here
            let mut held = saman::lock(&self.held);
            let Some(held) = held.get_mut(key) else {
                return;
            };
            if held.documents.1.get(&path).map(|d| d.version) != Some(document.version) {
                return;
            }
            let sure = !version.is_null() || document.version == 1;
            // the windows that wait for this text hear of its first report, also of one with nothing in it
            let first = held.reported.insert(path.clone(), sure).is_none();
            let mut kept = saman::lock(&self.problems);
            if problems.is_empty() {
                kept.remove(&entry).is_some() || first
            } else {
                let said = json!({"root": key.root, "server": key.server, "path": path, "problems": problems});
                // the same report again says nothing: the windows ask, and some servers then send it once more
                kept.insert(entry.clone(), said.clone()) != Some(said) || first
            }
        };
        if changed {
            self.changed(DIAGNOSTICS, entry);
        }
    }
}

pub struct Service<H: Host> {
    live: Arc<Live<H>>,
    table: Table<Live<H>>,
}

impl<H: Host> Service<H> {
    /// The service of HOST. It starts no server: the first question does.
    pub fn new(host: Arc<H>) -> Arc<Service<H>> {
        let instance = format!(
            "{}-{}",
            std::process::id(),
            crate::clock::wall_secs().to_bits()
        );
        let [servers, diagnostics] = [STORE, DIAGNOSTICS]
            .map(|store| straumr::Volatile::new(host.bus(), store, instance.clone()));
        let live = Arc::new(Live {
            host,
            held: Mutex::default(),
            seen: Mutex::default(),
            units: Mutex::default(),
            runs: AtomicU64::new(1),
            problems: Mutex::default(),
            unsaid: Mutex::default(),
            news: Arc::default(),
            #[cfg(test)]
            stand_in: Mutex::default(),
            servers,
            diagnostics,
        });
        crate::clock::spawn(
            "servers:problems",
            say(Arc::downgrade(&live), live.news.clone()),
        );
        let service = Arc::new(Service {
            table: Table::new(live.clone()),
            live,
        });
        service.follow_facts();
        service
    }

    pub fn host(&self) -> &H {
        &self.live.host
    }

    /// The settings and the deny list announce their changes: each server hears what refuses it then. A changed deny
    /// list ends every running server first: what it had in its sandbox is not what it may see now.
    fn follow_facts(self: &Arc<Self>) {
        let mut settings = self.live.host.settings().view_changes();
        let weak = Arc::downgrade(self);
        crate::clock::spawn("servers:settings", async move {
            while settings.changed().await.is_ok() {
                let Some(service) = weak.upgrade() else {
                    return;
                };
                service.table.facts_changed().await;
            }
        });
        if let Some(mut denied) = self.live.host.deny_changes() {
            let weak = Arc::downgrade(self);
            crate::clock::spawn("servers:deny", async move {
                while denied.changed().await.is_ok() {
                    let Some(service) = weak.upgrade() else {
                        return;
                    };
                    // the refusal ends each running server; the facts after it let the next one start
                    service.table.tell_all(&Event::Facts(Some(Refusal::Failed {
                        why: "the deny list changed".to_string(),
                    })));
                    service.table.facts_changed().await;
                }
            });
        }
    }

    /// The owner of KEY; its changes of state go to the bus.
    /// Why no server can run for the file PATH of ROOT here: it is off, not installed, no pack names one, or the
    /// folder is not trusted. None: one can, and a question to it that gets no answer is an error. A broken deny list is
    /// such an error, not a reason here.
    pub async fn cannot_run(&self, root: &Path, path: &Path) -> Option<String> {
        let Ok(key) = self.key_of(root, path) else {
            return Some("no pack names a language server for this file".to_owned());
        };
        match self.live.refused(&key).await {
            Some(Refusal::DenyListBroken { .. } | Refusal::Failed { .. }) | None => None,
            Some(refusal) => Some(refusal.words()),
        }
    }

    fn owner(&self, key: &ServerAt) -> Handle {
        let known = self.table.all().iter().any(|(k, _)| k == key);
        let handle = self.table.owner(key);
        if !known {
            let (mut phase, live, entry) =
                (handle.watch(), Arc::downgrade(&self.live), entry_of(key));
            let of = key.clone();
            crate::clock::spawn("servers:shown", async move {
                while phase.changed().await.is_ok() {
                    // not an idle stop: the next question starts it again, so a window that asks would undo the stop
                    let gone = matches!(
                        *phase.borrow_and_update(),
                        Phase::Off(Off::User)
                            | Phase::Refused(_)
                            | Phase::Crashed { .. }
                            | Phase::TooLarge { .. }
                    );
                    let Some(live) = live.upgrade() else { return };
                    if gone {
                        live.forget_server(&of);
                        // the windows ask again also for the problems that it answered itself
                        live.changed(DIAGNOSTICS, diagnostic_entry(&of, Path::new("")));
                    }
                    live.changed(STORE, entry.clone());
                }
            });
        }
        handle
    }

    fn key_of(&self, root: &Path, path: &Path) -> villa::Result<ServerAt> {
        let languages = self.live.host.languages();
        let server = language_of(&languages, path)
            .and_then(|language| server_for(&languages, language))
            .ok_or_else(|| villa::Error::unavailable(Refusal::NoServer.words()))?;
        Ok(ServerAt {
            root: root.to_path_buf(),
            server: server.id.clone(),
            place: Place::Here,
        })
    }

    /// The answer of the server of ASK's file. It waits up to `servers.wait` for one that starts; an error says why
    /// there is no answer.
    pub async fn ask(&self, ask: Ask) -> villa::Result<Value> {
        self.ask_until(ask, &tokio::sync::Notify::new()).await
    }

    /// [`Service::ask`] that ends with [`REPLACED`] when STOP is told while it waits for the server: never between
    /// two documents that the server is told of.
    pub async fn ask_until(&self, ask: Ask, stop: &tokio::sync::Notify) -> villa::Result<Value> {
        let unavailable = |why: String| villa::Error::unavailable(why);
        if !ask.path.starts_with(&ask.root) {
            return Err(villa::Error::invalid("the file is not in the folder"));
        }
        if let What::Rename {
            name: Some(name), ..
        } = &ask.what
            && (name.is_empty() || name.len() > NAME_MAX || name.chars().any(char::is_control))
        {
            return Err(villa::Error::invalid("that is no name"));
        }
        let key = self.key_of(&ask.root, &ask.path)?;
        let handle = self.owner(&key);
        let wait = Duration::from_secs(settings_of(&*self.live.host).wait);
        let listed = waits_not(&ask.what, ask.caller, ask.kind);
        let start = if listed { Duration::ZERO } else { wait };
        let ready = tokio::select! {
            ready = handle.ready(start) => ready,
            () = stop.notified() => return Err(replaced()),
        };
        match ready {
            Some(Ok(Phase::Ready { .. } | Phase::Turn { .. })) => {}
            Some(Err(_)) if listed => return Err(unavailable("the server is starting".into())),
            Some(Ok(Phase::Refused(refusal))) => return Err(unavailable(refusal.words())),
            Some(Ok(phase)) => {
                return Err(unavailable(format!("the server is {}", phase.name())));
            }
            Some(Err(_)) => {
                return Err(villa::Error::new(
                    villa::Kind::Timeout,
                    format!(
                        "the server is {}: it was not ready within {} s",
                        handle.phase().name(),
                        wait.as_secs()
                    ),
                ));
            }
            None => return Err(unavailable("the hub ends".into())),
        }
        let turns = saman::lock(&self.live.held)
            .entry(key.clone())
            .or_default()
            .turns
            .clone();
        loop {
            let turn = tokio::select! {
                turn = turns.take(ask.caller) => {
                    turn.ok_or_else(|| unavailable("the hub ends".into()))?
                }
                () = stop.notified() => return Err(replaced()),
            };
            let client = handle
                .client()
                .await
                .ok_or_else(|| unavailable("the server ended".into()))?;
            let answered = self
                .in_turn(&key, (&handle, &client), &ask, &turn, wait, stop)
                .await;
            handle.tell(Event::TurnEnded);
            // an agent's turn that a person stopped starts again
            if let Some(answer) = answered? {
                self.measure(&key).await;
                return Ok(answer);
            }
        }
    }

    /// One turn: the server gets the view, then the question. `None`: a person waits, and this agent's turn ended.
    async fn in_turn(
        &self,
        key: &ServerAt,
        (handle, client): (&Handle, &Arc<Client>),
        ask: &Ask,
        turn: &Turn,
        wait: Duration,
        stop: &tokio::sync::Notify,
    ) -> villa::Result<Option<Value>> {
        let failed = |e: crate::client::Failure| villa::Error::unavailable(e.to_string());
        let lies = match &ask.over {
            Some(over) => Texts {
                texts: (**over).clone(),
                unknown: Vec::new(),
            },
            None => self.live.host.texts(&ask.root, ask.conn, ask.kind).await?,
        };
        let (want, unknown) = (lies.texts, lies.unknown);
        if unknown.contains(&ask.path) {
            return Err(villa::Error::unavailable(
                "the editor's text of this file is not known",
            ));
        }
        let number = view::hash(ask.kind, &want);
        let reload = self.live.entry_for(key).and_then(|(_, entry)| entry.reload);
        let (mut open, columns, pulls, heard) = {
            let mut held = saman::lock(&self.live.held);
            let held = held.entry(key.clone()).or_default();
            let connection = Arc::as_ptr(client) as usize;
            // a server that started again has no document
            if held.documents.0 != connection {
                held.documents = (connection, BTreeMap::new());
                held.reported.clear();
                held.reload = None;
                self.live.forget_server(key);
            }
            (
                held.documents.1.clone(),
                held.columns,
                held.pulls,
                held.reload,
            )
        };
        let asked = vec![ask.path.clone()];
        let files: Vec<PathBuf> = reload
            .iter()
            .flat_map(|r| r.files.iter().map(|f| ask.root.join(f)))
            .collect();
        let (steps, mut unseen, open, now) = crate::clock::blocking(move |b| {
            let disk = |path: &Path| eitri::fs::read_to_string(b, path).ok();
            // a write of the last two seconds can have the time of the one before it: such a file has no stamp
            let stamp = |path: &Path| {
                let found = eitri::fs::metadata(b, path).ok()?;
                let written = found.modified().ok()?;
                let old = written
                    .elapsed()
                    .is_ok_and(|age| age > Duration::from_secs(2));
                old.then_some((found.len(), written))
            };
            // the server is told of a change in the files of the project when the next question comes
            let now: BTreeMap<PathBuf, String> = files
                .into_iter()
                .filter_map(|f| {
                    let text = want.get(&f).cloned().or_else(|| disk(&f))?;
                    Some((f, text))
                })
                .collect();
            let (steps, unseen) = view::steps(&mut open, &want, &asked, stamp, disk);
            (steps, unseen, open, view::hash(Kind::Reads, &now))
        })
        .await?;
        if unseen.contains(&ask.path) {
            return Err(villa::Error::unavailable(
                "the server cannot see that the file is gone",
            ));
        }
        unseen.extend(unknown);
        handle.tell(Event::TurnBegan(number));
        // what is held is what the server got, also when this call is dropped or a step is over its limit: a document
        // with no step is as the server has it, and one with a step is noted as its step goes
        {
            let stepped: BTreeSet<&Path> = steps.iter().map(view::Send::path).collect();
            let mut held = saman::lock(&self.live.held);
            let held = held.entry(key.clone()).or_default();
            for (path, doc) in &open {
                if !stepped.contains(path.as_path()) {
                    held.documents.1.insert(path.clone(), doc.clone());
                }
            }
        }
        for gone in &unseen {
            self.live.forget(&diagnostic_entry(key, gone));
        }
        for step in steps {
            // `notify` queues the step before it first waits
            {
                let mut held = saman::lock(&self.live.held);
                let held = held.entry(key.clone()).or_default();
                view::note(&mut held.documents.1, &open, step.path());
                held.reported.remove(step.path());
            }
            // what the server said of the text before is of another text
            self.live.forget(&diagnostic_entry(key, step.path()));
            let (method, params) = match step {
                view::Send::Close { path } => (
                    "textDocument/didClose",
                    json!({"textDocument": {"uri": answers::uri_of(&path)}}),
                ),
                view::Send::Open {
                    path,
                    version,
                    text,
                } => (
                    "textDocument/didOpen",
                    json!({"textDocument": {
                        "uri": answers::uri_of(&path),
                        "languageId": language_of(&self.live.host.languages(), &path).unwrap_or_default(),
                        "version": version,
                        "text": text,
                    }}),
                ),
                view::Send::Change {
                    path,
                    version,
                    text,
                } => (
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": answers::uri_of(&path), "version": version},
                        "contentChanges": [{"text": text}],
                    }),
                ),
            };
            client.notify(method, params, wait).await.map_err(failed)?;
        }
        if let Some(reload) = reload
            && heard.is_some_and(|heard| heard != now)
        {
            client
                .request(&reload.method, Value::Null, wait)
                .await
                .map_err(failed)?;
        }
        // noted after the server heard of it: else it is said again
        saman::lock(&self.live.held)
            .entry(key.clone())
            .or_default()
            .reload = Some(now);
        let (method, params) = {
            let text = |path: &Path| open.get(path).map(|d| d.text.clone());
            let over = Over {
                columns,
                text: &text,
            };
            request_of(&ask.what, &ask.path, &over)?
        };
        // a dropped request is taken back from the server; only an agent's turn is ever stopped
        let request = |method: &'static str, params: Value| async move {
            tokio::select! {
                result = client.request(method, params, wait) => Ok(Some(result)),
                () = turn.stopped() => Ok(None),
                () = stop.notified() => Err(replaced()),
            }
        };
        // a server with no pull provider sends its problems by itself: it is not asked
        let silent = matches!(ask.what, What::Diagnostics)
            && !pulls
            && !client.registrations().iter().any(|r| r.method == method);
        let prepared = if silent {
            Ok(Value::Null)
        } else {
            let Some(prepared) = request(method, params.clone()).await? else {
                return Ok(None);
            };
            prepared
        };
        let result = match (&ask.what, prepared) {
            (What::Rename { name, .. }, prepared) => {
                let prepared = match prepared {
                    Ok(range) if range.is_null() => {
                        return Err(villa::Error::refused(NOT_HERE));
                    }
                    Ok(range) => range,
                    // a server with no prepareRename says it when the rename itself is asked
                    Err(crate::client::Failure::Server { code, .. }) if code == NOT_SERVED => {
                        Value::Null
                    }
                    Err(e) => return Err(failed(e)),
                };
                match name {
                    None => prepared,
                    Some(name) => {
                        let mut params = params;
                        params["newName"] = json!(name);
                        match request("textDocument/rename", params).await? {
                            Some(edit) => edit.map_err(failed)?,
                            None => return Ok(None),
                        }
                    }
                }
            }
            (_, prepared) => prepared.map_err(failed)?,
        };
        let (what, path, root) = (ask.what.clone(), ask.path.clone(), ask.root.clone());
        let mut readable = self
            .live
            .entry_for(key)
            .map(|(_, entry)| caches(&entry, self.live.host.home().as_deref()))
            .unwrap_or_default();
        readable.extend([root, PathBuf::from("/usr")]);
        let mut answer = crate::clock::blocking(move |b| {
            // a server can name a file that it has no document of; it is read once, and only where the server reads
            let read: RefCell<HashMap<PathBuf, Option<String>>> = RefCell::default();
            let text = |path: &Path| {
                if let Some(doc) = open.get(path) {
                    return Some(doc.text.clone());
                }
                if !readable.iter().any(|r| path.starts_with(r)) {
                    return None;
                }
                read.borrow_mut()
                    .entry(path.to_path_buf())
                    .or_insert_with(|| eitri::fs::read_to_string(b, path).ok())
                    .clone()
            };
            let over = Over {
                columns,
                text: &text,
            };
            answer_of(&what, &path, &result, &over)
        })
        .await??;
        if matches!(ask.what, What::Rename { name: Some(_), .. }) {
            self.check_writable(&ask.root, ask.caller, &answer).await?;
        }
        if matches!(ask.what, What::Diagnostics) {
            let entry = diagnostic_entry(key, &ask.path);
            let sure = saman::lock(&self.live.held)
                .get(key)
                .and_then(|h| h.reported.get(&ask.path).copied());
            // a person is shown a report that can be of the text before; an agent never is
            let pushed = match sure {
                Some(true) => true,
                Some(false) => ask.caller == Caller::Person,
                None => false,
            };
            let pushed = pushed
                .then(|| saman::lock(&self.live.problems).get(&entry).cloned())
                .flatten()
                .and_then(|said| said["problems"].as_array().cloned())
                .unwrap_or_default();
            // nothing is known yet of this text: the window keeps the marks that it has
            if silent && sure.is_none() {
                answer["pending"] = json!(true);
            }
            // for an agent, silence is no pass
            if join_pushed(&mut answer, &pushed) == 0 && silent && ask.caller == Caller::Agent {
                return Err(villa::Error::unavailable(
                    "the server sends its problems by itself and has sent none of this text: that does not say that there are none",
                ));
            }
        }
        // a file can be denied after the server's start: nothing of it leaves
        self.drop_denied(&mut answer).await?;
        let cut = cut_lists(&mut answer);
        answer["server"] = json!(key.server);
        answer["view"] = json!(number);
        answer["not_seen"] = json!(unseen);
        answer["cut"] = json!(cut);
        Ok(Some(answer))
    }

    /// Fails a change of files of ROOT whole, naming the first file that it may not write.
    async fn check_writable(
        &self,
        root: &Path,
        caller: Caller,
        answer: &Value,
    ) -> villa::Result<()> {
        let mut paths = BTreeSet::new();
        each_path(&answer["edits"], &mut |p| {
            paths.insert(p.to_path_buf());
        });
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        let private = self.live.host.refusals(paths.clone()).await?;
        let other = self.live.host.unwritable(root, paths.clone()).await?;
        for ((path, private), other) in paths.iter().zip(private).zip(other) {
            let shown = path.strip_prefix(root).unwrap_or(path);
            if let Some(why) = unwritable_why(caller, private.is_some(), other, shown) {
                return Err(no_rename(&why));
            }
        }
        Ok(())
    }

    /// Takes out of ANSWER every place and edit of a file that the user keeps out.
    async fn drop_denied(&self, answer: &mut Value) -> villa::Result<()> {
        let mut paths = Vec::new();
        each_path(answer, &mut |p| paths.push(p.to_path_buf()));
        if paths.is_empty() {
            return Ok(());
        }
        let refusals = self.live.host.refusals(paths.clone()).await?;
        let denied: Vec<PathBuf> = paths
            .into_iter()
            .zip(refusals)
            .filter_map(|(p, r)| r.map(|_| p))
            .collect();
        if !denied.is_empty() {
            refuse_denied(answer, &denied)?;
            drop_paths(answer, &denied);
        }
        Ok(())
    }

    /// Reads the peak of the server's scope: what the need of its next start is.
    async fn measure(&self, key: &ServerAt) {
        let Some(unit) = saman::lock(&self.live.units).get(key).cloned() else {
            return;
        };
        let Some(peak) = kanna::scope_peak(&format!("{unit}.scope")).await else {
            return;
        };
        let mut seen = saman::lock(&self.live.seen);
        let seen = seen.entry(key.server.clone()).or_default();
        *seen = (*seen).max(peak >> 20);
    }

    /// The connection CONN holds the server of PATH, or with ON false lets it go.
    pub fn hold(&self, root: &Path, path: &Path, conn: u64, on: bool) -> villa::Result<()> {
        let handle = self.owner(&self.key_of(root, path)?);
        let (who, what) = (conn.to_string(), path.display().to_string());
        handle.tell(if on {
            Event::Hold(who, what)
        } else {
            Event::Release(who, what)
        });
        Ok(())
    }

    /// A connection ended: its holds go.
    pub fn closed(&self, conn: u64) {
        self.table.tell_all(&Event::Closed(conn.to_string()));
    }

    /// The user starts the server ID of ROOT.
    pub async fn start(&self, root: &Path, id: &str) -> villa::Result<()> {
        let key = self.key(root, id)?;
        let refusal = self.live.refused(&key).await;
        self.owner(&key).tell(Event::UserStart(refusal.clone()));
        match refusal {
            Some(refusal) => Err(villa::Error::unavailable(refusal.words())),
            None => Ok(()),
        }
    }

    /// The user stops the server ID of ROOT; no question starts it again.
    pub fn stop(&self, root: &Path, id: &str) -> villa::Result<()> {
        self.owner(&self.key(root, id)?).tell(Event::UserStop);
        Ok(())
    }

    fn key(&self, root: &Path, id: &str) -> villa::Result<ServerAt> {
        server(&self.live.host.languages(), id)
            .ok_or_else(|| villa::Error::invalid(format!("no pack names a server {id:?}")))?;
        Ok(ServerAt {
            root: root.to_path_buf(),
            server: id.to_string(),
            place: Place::Here,
        })
    }

    /// What the servers said by themselves about the files of ROOT.
    pub fn problems(&self, root: &Path) -> Vec<Value> {
        saman::lock(&self.live.problems)
            .values()
            .filter(|v| v["root"].as_str().map(Path::new) == Some(root))
            .cloned()
            .collect()
    }

    /// Every server that was asked for, and every server that a pack names with what it needs.
    pub async fn status(&self) -> Value {
        let servers = settings_of(&*self.live.host);
        let room = self.live.host.memory().await;
        let running: Vec<Value> = self
            .table
            .all()
            .into_iter()
            .map(|(key, handle)| {
                let phase = handle.phase();
                let why = match &phase {
                    Phase::Refused(refusal) => Some(refusal.words()),
                    Phase::Loading(what) => Some(what.clone()),
                    Phase::Crashed { log, .. } => Some(log.clone()),
                    _ => None,
                };
                json!({"root": key.root, "server": key.server, "state": phase.name(), "why": why})
            })
            .collect();
        let languages = self.live.host.languages();
        let known: Vec<Value> = languages
            .manifests()
            .iter()
            .flat_map(|m| m.servers.iter().map(move |s| (&m.pack, s)))
            .map(|(pack, s)| {
                let each = servers.each.get(&s.id).cloned().unwrap_or_default();
                let key = ServerAt {
                    root: PathBuf::new(),
                    server: s.id.clone(),
                    place: Place::Here,
                };
                let need = self.live.need(&key, &servers, room.total);
                json!({
                    "server": s.id,
                    "pack": pack,
                    "languages": s.languages,
                    "on": each.on,
                    "command": each.command,
                    "need": need,
                    "limit": memory::limit(need, room.total),
                    "fits": need <= room.free,
                    "project_code": s.project_code,
                })
            })
            .collect();
        json!({
            "here": servers.here,
            "hard_limit": cfg!(target_os = "linux"),
            "memory": {"total": room.total, "free": room.free},
            "running": running,
            "servers": known,
        })
    }
}

/// The entry of the store [`DIAGNOSTICS`] for what the server of KEY says of PATH.
fn diagnostic_entry(key: &ServerAt, path: &Path) -> String {
    format!("{}\u{1f}{}", entry_of(key), path.display())
}

/// Ends every list of V at [`LIST_MAX`]; whether one was cut. A list of edits is never cut: a part of it would break
/// the code ([`answers::EDITS_MOST`] is its limit).
fn cut_lists(v: &mut Value) -> bool {
    match v {
        // `|`, not `any`: every list is ended, also after the first one that was cut
        Value::Object(all) => all
            .iter_mut()
            .filter(|(key, _)| !matches!(key.as_str(), "edits" | "versions"))
            .fold(false, |cut, (_, v)| cut | cut_lists(v)),
        Value::Array(all) => {
            let long = all.len() > LIST_MAX;
            all.truncate(LIST_MAX);
            all.iter_mut().fold(long, |cut, v| cut | cut_lists(v))
        }
        _ => false,
    }
}

/// F for each `path` of a place or an edit in V.
fn each_path(v: &Value, f: &mut impl FnMut(&Path)) {
    match v {
        Value::Object(all) => {
            if let Some(path) = all.get("path").and_then(Value::as_str) {
                f(Path::new(path));
            }
            all.values().for_each(|v| each_path(v, f));
        }
        Value::Array(all) => all.iter().for_each(|v| each_path(v, f)),
        _ => {}
    }
}

/// V without the list entries whose `path` is one of DENIED.
fn drop_paths(v: &mut Value, denied: &[PathBuf]) {
    match v {
        Value::Object(all) => all.values_mut().for_each(|v| drop_paths(v, denied)),
        Value::Array(all) => {
            all.retain(|v| {
                let path = v.get("path").and_then(Value::as_str);
                !path.is_some_and(|p| denied.iter().any(|d| d == Path::new(p)))
            });
            all.iter_mut().for_each(|v| drop_paths(v, denied));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests_server;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_the_server_of_its_language() {
        let all = skald::builtin::opened();
        assert_eq!(language_of(&all, Path::new("/w/a.rs")), Some("rust"));
        assert!(server_for(&all, "rust").is_some());
        assert_eq!(language_of(&all, Path::new("/w/a.unknown")), None);
    }

    #[test]
    fn the_folder_and_the_project_code_go_into_the_settings_only_as_the_user_allows() {
        let all = skald::builtin::opened();
        let entry = server_for(&all, "rust").expect("the pack");
        let off = configuration(entry, false, "/own");
        let on = configuration(entry, true, "/own");
        assert_ne!(off, on);
        assert!(!off.to_string().contains("{folder}"));
    }

    #[test]
    fn a_list_of_edits_is_never_cut() {
        let mut answer = json!({"edits": vec![0; 400], "places": vec![0; 400]});
        assert!(cut_lists(&mut answer));
        assert_eq!(answer["edits"].as_array().unwrap().len(), 400);
        assert_eq!(answer["places"].as_array().unwrap().len(), LIST_MAX);
    }

    #[test]
    fn one_edit_of_a_denied_file_refuses_the_whole_list() {
        let denied = [PathBuf::from("/w/secret")];
        let edits = json!([{"path": "/w/a.rs"}, {"path": "/w/secret"}]);
        let mut answer = json!({"actions": [{"edits": edits}]});
        refuse_denied(&mut answer, &denied).unwrap();
        assert_eq!(answer["actions"][0]["edits"], json!([]));
        assert!(answer["actions"][0]["refused"].is_string());
        assert!(refuse_denied(&mut json!({"edits": edits}), &denied).is_err());
    }

    // Proves: `tx check` and an agent's read wait for no server that loads; a change and a person do.
    #[test]
    fn a_check_and_a_read_of_an_agent_do_not_wait_for_a_server() {
        let at = What::Definition(At { line: 0, column: 0 });
        assert!(waits_not(&What::Diagnostics, Caller::Agent, Kind::Changes));
        assert!(waits_not(&at, Caller::Agent, Kind::Reads));
        assert!(!waits_not(&at, Caller::Agent, Kind::Changes));
        assert!(!waits_not(&at, Caller::Person, Kind::Reads));
    }

    // Proves: an agent does not learn the name of a kept out file from a refused change; a person does.
    #[test]
    fn a_refused_change_names_no_kept_out_file_to_an_agent() {
        let shown = Path::new("secret/key.py");
        let agent = unwritable_why(Caller::Agent, true, None, shown).unwrap();
        assert!(!agent.contains("secret"), "{agent}");
        let person = unwritable_why(Caller::Person, true, None, shown).unwrap();
        assert!(person.contains("secret/key.py"), "{person}");
        assert_eq!(unwritable_why(Caller::Agent, false, None, shown), None);
    }

    #[test]
    fn a_denied_file_is_not_in_an_answer() {
        let mut answer = json!({"places": [{"path": "/w/a"}, {"path": "/w/secret"}]});
        drop_paths(&mut answer, &["/w/secret".into()]);
        assert_eq!(answer, json!({"places": [{"path": "/w/a"}]}));
    }
}
