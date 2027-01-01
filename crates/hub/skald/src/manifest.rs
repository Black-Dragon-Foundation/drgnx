//! `pack.toml` as types (design §3.2). Every field is frozen here: `deny_unknown_fields` everywhere, so a misspelt or
//! future key is refused with its path and its line. A key is the field's name (`tree_sha256`).

use serde::Deserialize;

/// The manifest format this crate reads. A pack says it in `schema`.
pub const SCHEMA: i64 = 1;

/// The most a manifest may hold, in bytes.
const MAX_BYTES: usize = 256 * 1024;

/// The longest `[hrafn] lang`, in bytes: the index keeps the name of a language in this room.
pub const MAX_LANG_NAME: usize = 31;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The pack's name (also its folder in the catalog). `extension.toml` says it (`id`), and the other fields that all
    /// parts share: a pack with no such file says them here.
    #[serde(default)]
    pub pack: String,
    /// The manifest format; `SCHEMA`. (The formatter is `format`; this is `schema`.)
    pub schema: i64,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub files: Files,
    #[serde(default)]
    pub grammars: Vec<Grammar>,
    #[serde(default)]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub servers: Vec<Server>,
    #[serde(default)]
    pub format: Option<Format>,
    #[serde(default)]
    pub hrafn: Option<Hrafn>,
    #[serde(default)]
    pub origin: Option<Origin>,
    #[serde(default)]
    pub adapters: Vec<Adapter>,
    #[serde(default)]
    pub inline: Option<Inline>,
    #[serde(default)]
    pub requires: Requires,
    /// The signs of a comment: what the command that comments lines puts in.
    #[serde(default)]
    pub comments: Option<Comments>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub maintainers: Vec<String>,
    /// The agent program of `extension.toml`'s part `agent` (`agent.toml`); no key of `pack.toml`.
    #[serde(skip)]
    pub agent: Option<crate::agent::Agent>,
    /// Why the agent part was not taken. The other parts stay usable.
    #[serde(skip)]
    pub agent_refused: Option<String>,
}

/// `[comments]`: the sign that makes the rest of a line a comment, and the two signs round one, when the language has
/// them.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Comments {
    #[serde(default)]
    pub line: Option<String>,
    #[serde(default)]
    pub block: Option<[String; 2]>,
}

/// `extension.toml`: what all parts of an extension share. A key stands in it or in a part's file, never in both.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    /// The format; [`SCHEMA`].
    pub schema: i64,
    /// The extension's name, and its folder's.
    pub id: String,
    pub name: String,
    pub version: String,
    pub license: String,
    #[serde(default)]
    pub maintainers: Vec<String>,
    /// The lowest drgnx version that reads it.
    #[serde(default)]
    pub needs: Option<String>,
    pub parts: Parts,
}

/// The file of each part of an extension.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Parts {
    /// The language part, a `pack.toml`.
    #[serde(default)]
    pub language: Option<String>,
    /// An agent program, an `agent.toml` ([`crate::agent`]).
    #[serde(default)]
    pub agent: Option<String>,
}

/// The keys that `extension.toml` owns, with their names in [`Manifest`].
const SHARED: [&str; 5] = ["pack", "name", "version", "license", "maintainers"];

/// Which files are the language's.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Files {
    /// Extensions without the dot.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Folder names under which another pack that claims one of the extensions has the file; everywhere else this
    /// pack has it.
    #[serde(default)]
    pub leaves: Vec<String>,
    /// Whole file names (`Makefile`).
    #[serde(default)]
    pub names: Vec<String>,
    /// Regexps on the interpreter's base name of a `#!` line (`^kotlin`, N2).
    #[serde(default)]
    pub shebangs: Vec<String>,
    /// The Emacs `auto-mode-alist` regexp.
    #[serde(default)]
    pub mode_regexp: Option<String>,
}

/// A grammar unit, keyed by its language name. Owned (repo + commit + tree hash) or referenced (`from_pack`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Grammar {
    pub name: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub tree_sha256: Option<String>,
    /// The folder holding `parser.c` (default `src`).
    #[serde(default)]
    pub src: Option<String>,
    /// Must load before the pack's mode is remapped.
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub from_pack: Option<String>,
    /// For the second grammar of a language (`NAME-inline`): the longest text of one inline part, in bytes, that it
    /// reads. A longer part stays plain, and the colours of the first grammar stay.
    #[serde(default)]
    pub part_bytes_most: Option<usize>,
}

/// The Emacs side: `(:generic t)`, `(:ts MODE :builtin t [:classic MODE])`, `(:ts MODE :package PKG [:classic MODE])`,
/// or `(:classic MODE)` alone for a language with no tree-sitter mode (a format-only pack: Terraform, Dart).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Mode {
    #[serde(default)]
    pub generic: bool,
    #[serde(default)]
    pub ts: Option<String>,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub package: Option<String>,
    /// The classic mode `ts` is remapped from (`major-mode-remap-alist`).
    #[serde(default)]
    pub classic: Option<String>,
    /// The generic mode's indentation: `(NODE-KIND . OFFSET)` rules (§3.4).
    #[serde(default)]
    pub indent: Vec<(String, i64)>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub id: String,
    /// The languages that the server answers for, by the names of their packs.
    #[serde(default)]
    pub languages: Vec<String>,
    pub command: Vec<String>,
    /// Folders of the user's home (`~/...`) that the server reads besides the project: its toolchain and its package
    /// sources.
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub find: Option<Find>,
    #[serde(default)]
    pub install: Option<Install>,
    /// How the server says that it is ready; absent: it says nothing.
    #[serde(default)]
    pub ready: Option<Ready>,
    /// What the server gets at `initialize`.
    #[serde(default)]
    pub initialize: Initialize,
    /// The server's settings while no code of the project runs. A string may hold `{folder}`, the server's own folder.
    #[serde(default)]
    pub settings: toml::Table,
    /// The settings that go over `settings` when the user allows the project's code.
    #[serde(default)]
    pub settings_with_project_code: toml::Table,
    /// What the server can run of the project, in words for the user.
    #[serde(default)]
    pub project_code: Option<String>,
    /// The server cannot work without running code of the project: it starts only where the user allows that.
    #[serde(default)]
    pub needs_project_code: bool,
    /// The memory that the server is expected to need, in MiB.
    #[serde(default)]
    pub memory: Option<u64>,
    /// How the server reads the project again, where it can be told.
    #[serde(default)]
    pub reload: Option<Reload>,
}

/// How a server says that it is ready.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "rule", rename_all = "lowercase", deny_unknown_fields)]
pub enum Ready {
    /// It is ready once it answered `initialize`, and that is not proved.
    Initialized,
    /// It is ready while no work-done progress is open.
    Progress,
    /// It sends METHOD with FIELD in its parameters: a value of VALUES means ready.
    Notification {
        method: String,
        field: String,
        values: Vec<toml::Value>,
        /// A field of the same notification, and the values that say the server cannot work.
        #[serde(default)]
        failed_field: Option<String>,
        #[serde(default)]
        failed_values: Vec<toml::Value>,
    },
}

/// What a server gets at `initialize`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Initialize {
    /// Client capabilities that go over the service's own.
    #[serde(default)]
    pub capabilities: toml::Table,
    /// The key of `settings` whose value is sent as `initializationOptions`.
    #[serde(default)]
    pub options_from: Option<String>,
}

/// A request that makes the server read the project again, and the files whose change asks for it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Reload {
    pub method: String,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Find {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub python_module: Option<String>,
    #[serde(default)]
    pub tools: Option<String>,
}

/// How to get a program (F19). Run only on a click.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Install {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub into: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub platforms: Vec<Platform>,
    #[serde(default)]
    pub pip: Option<String>,
    #[serde(default)]
    pub hash: Option<String>,
    /// A system package command: shown, never run.
    #[serde(default)]
    pub system: Option<String>,
    /// The version this download is pinned at, for the doctor (`pinned 21.0.5, installed 21.0.4`).
    #[serde(default)]
    pub version: Option<String>,
    /// A single file (a jar) instead of an archive: the download is written to `tools/INTO/FILE`.
    #[serde(default)]
    pub file: Option<String>,
    /// Several downloads for one adapter (a JDK, a language server, a plugin): all or none.
    #[serde(default)]
    pub parts: Vec<Install>,
}

impl Install {
    /// The recipe as the hub reads it (`debug/install.rs`): a JSON object with the keys of the manifest, unset ones left out.
    pub fn to_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for (k, v) in [
            ("url", &self.url),
            ("sha256", &self.sha256),
            ("into", &self.into),
            ("root", &self.root),
            ("pip", &self.pip),
            ("hash", &self.hash),
            ("system", &self.system),
            ("file", &self.file),
            ("version", &self.version),
        ] {
            if let Some(v) = v {
                m.insert(k.into(), v.clone().into());
            }
        }
        if !self.platforms.is_empty() {
            let rows = self.platforms.iter().map(|p| {
                let mut r = serde_json::Map::new();
                r.insert("platform".into(), p.platform.clone().into());
                r.insert("url".into(), p.url.clone().into());
                if let Some(h) = &p.sha256 {
                    r.insert("sha256".into(), h.clone().into());
                }
                if let Some(root) = &p.root {
                    r.insert("root".into(), root.clone().into());
                }
                serde_json::Value::Object(r)
            });
            m.insert("platforms".into(), rows.collect());
        }
        if !self.parts.is_empty() {
            m.insert(
                "parts".into(),
                self.parts.iter().map(Install::to_json).collect(),
            );
        }
        serde_json::Value::Object(m)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub platform: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    /// The folder of the archive that becomes the install on this platform, when it differs (a JDK's `Contents/Home`).
    #[serde(default)]
    pub root: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Format {
    /// The formatter's name; none for a pack that only says which config files mean "this project formats".
    #[serde(default)]
    pub formatter: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    /// On for every file of the pack's modes, not only under a project config.
    #[serde(default)]
    pub standard: bool,
    #[serde(default)]
    pub config_files: Vec<String>,
}

/// What Hrafn reads (design §4.1).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Hrafn {
    /// The stored language name (`shell`, not `bash`).
    pub lang: String,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub chunks: Option<String>,
    #[serde(default)]
    pub docs: Option<Docs>,
    /// One character: the structural search's metavariable sigil.
    #[serde(default)]
    pub sigil: Option<String>,
    #[serde(default)]
    pub helpers: Vec<Helper>,
    /// The extensions the index reads as this language, when they are not all of `[files] extensions`.
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    /// Endings of a file name that mark a test (`_test.rs`).
    #[serde(default)]
    pub tests: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Docs {
    #[serde(default)]
    pub line: Option<String>,
    #[serde(default)]
    pub block: Option<String>,
    /// What documents a top-level definition itself (Rust: its `///` lines); the others take their form's doc.
    #[serde(default)]
    pub top: Vec<DocMember>,
    /// What documents a member of a container.
    #[serde(default)]
    pub members: Vec<DocMember>,
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DocMember {
    Line,
    Block,
    Docstring,
}

/// The closed set of named Rust helpers (design §4.2); a new one is a Rust change with a review.
#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Helper {
    JsCallbackBody,
    CDeclaratorName,
    /// A form has no body field: its own child forms are its members.
    LispForms,
}

/// Origin trails: ast-grep templates for a variable's declaration.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    #[serde(default)]
    pub decls: Vec<String>,
}

/// A debug adapter.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub id: String,
    pub name: String,
    pub types: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub tested: bool,
    #[serde(default)]
    pub find: Option<Find>,
    #[serde(default)]
    pub start: Option<Start>,
    #[serde(default)]
    pub defaults: Vec<serde_json::Value>,
    #[serde(default)]
    pub install: Option<Install>,
    #[serde(default)]
    pub not_built_in: bool,
    /// The adapter can record a run. Only a word for the view before a start: then the adapter's answer decides.
    #[serde(default)]
    pub records: bool,
    /// The adapter can read the program's memory; as `records`.
    #[serde(default)]
    pub memory: bool,
    /// The expression of the language for the current thread. It runs in the user's program: only an extension of
    /// the signed list gives one.
    #[serde(default)]
    pub thread: Option<String>,
    /// The text of a value: an expression with one `{expr}`; as `thread`.
    #[serde(default)]
    pub value: Option<String>,
    /// The files of the folder that the debugger runs.
    #[serde(default)]
    pub helpers: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default)]
    pub stdio: Option<Vec<String>>,
    #[serde(default)]
    pub tcp: Option<Vec<String>>,
    /// An adapter that lives inside a language server (java-debug in jdtls): the hub starts the server, asks it for the
    /// adapter's port and connects DAP there. Built-in packs only (`check`).
    #[serde(default)]
    pub lsp_command: Option<LspCommand>,
}

/// How to reach a DAP server a language server opens (`docs/develop/debugging.md`, "The lsp-command start kind").
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LspCommand {
    /// The server's command line: `{tools}`, `{root}`, `{session}`, `{os}` and `{glob:DIR/PATTERN}` are filled in.
    pub server: Vec<String>,
    /// The LSP session's root folder (default `{root}`, the launch's project folder).
    #[serde(default)]
    pub root: Option<String>,
    /// `initializationOptions`, as data; every string in it is filled in like the command line.
    #[serde(default)]
    pub init_options: Option<serde_json::Value>,
    /// The `workspace/executeCommand` whose answer is the DAP server's TCP port.
    pub debug_command: String,
    #[serde(default)]
    pub debug_args: Vec<String>,
    /// Steps that complete the launch configuration from the server before the DAP `launch`.
    #[serde(default)]
    pub fill: Vec<Fill>,
    /// Open the launch's file in the server (`textDocument/didOpen`) once it is ready: a server such as jdtls makes the
    /// project of a lone file only when it is opened.
    #[serde(default)]
    pub open_file: Option<OpenFile>,
}

/// What `textDocument/didOpen` says of the file.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OpenFile {
    pub language_id: String,
}

/// One `fill` step: a server command whose answer (strings only) goes into the launch configuration.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Fill {
    pub command: String,
    /// Strings: `${config:KEY}` is a key of the launch configuration, `${file}` the current file, `{root-uri}` the root.
    #[serde(default)]
    pub args: Vec<String>,
    /// When the answer is a list of objects, the first whose FIELD equals the filled-in value.
    #[serde(default)]
    pub select: Option<Select>,
    /// Run only when the launch configuration has no such key.
    #[serde(default)]
    pub when_missing: Option<String>,
    /// While the answer is an empty list, ask again every half second for up to this many seconds (a project still
    /// being imported lists nothing yet).
    #[serde(default)]
    pub retry_empty: Option<u64>,
    #[serde(default)]
    pub into: Vec<Put>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Select {
    pub field: String,
    pub equals: String,
}

/// Where a launch key's value lives in the (selected) answer: a field, an index, or the whole answer.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Put {
    pub key: String,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub index: Option<usize>,
    /// The answer may lack it (a lone file's project has no name): then the key is left out.
    #[serde(default)]
    pub optional: bool,
}

/// Inline values: node kinds, and a query for "not a value".
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Inline {
    #[serde(default)]
    pub functions: Vec<String>,
    #[serde(default)]
    pub loops: Vec<String>,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    #[serde(default)]
    pub packs: Vec<String>,
    #[serde(default)]
    pub packages: Vec<String>,
}

/// Why a manifest was not read: where in it, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackError {
    /// The field path (`grammars[0].commit`), when the problem has one.
    pub path: Option<String>,
    pub message: String,
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.path {
            Some(p) => write!(f, "{p}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for PackError {}

fn plain(message: impl Into<String>) -> PackError {
    PackError {
        path: None,
        message: message.into(),
    }
}

/// The manifest in BYTES (`pack.toml`), every field known. The format version is checked (`schema` must be `SCHEMA`);
/// the other rules are `check::check`'s.
pub fn read(bytes: &[u8]) -> Result<Manifest, PackError> {
    let m = read_part(bytes)?;
    // a lone `pack.toml` (a pack of before `extension.toml`) says all of it itself
    for (key, value) in [
        ("pack", &m.pack),
        ("version", &m.version),
        ("name", &m.name),
        ("license", &m.license),
    ] {
        if value.is_empty() {
            return Err(plain(format!("pack.toml: missing field `{key}`")));
        }
    }
    checked(m)
}

/// The language part PART of the extension whose `extension.toml` is EXTENSION: the manifest of the two. A key that
/// `extension.toml` owns is refused in the part.
pub fn read_extension(extension: &[u8], part: &[u8]) -> Result<Manifest, PackError> {
    let e = extension_of(extension)?;
    let table: toml::Table = std::str::from_utf8(part)
        .ok()
        .and_then(|t| toml::from_str(t).ok())
        .unwrap_or_default();
    if let Some(key) = SHARED.iter().find(|k| table.contains_key(**k)) {
        return Err(PackError {
            path: Some((*key).to_owned()),
            message: "extension.toml holds this key: it must not stand in pack.toml too".into(),
        });
    }
    let mut m = read_part(part)?;
    m.pack = e.id;
    m.name = e.name;
    m.version = e.version;
    m.license = e.license;
    m.maintainers = e.maintainers;
    checked(m)
}

/// The `extension.toml` in BYTES, every field known.
pub fn extension_of(bytes: &[u8]) -> Result<Extension, PackError> {
    let text = std::str::from_utf8(bytes).map_err(|e| plain(format!("extension.toml: {e}")))?;
    let e: Extension = toml::from_str(text)
        .map_err(|e| plain(format!("extension.toml: {}", with_line(text, &e))))?;
    if e.schema != SCHEMA {
        return Err(plain(format!(
            "extension.toml: format {} needs a newer drgnx",
            e.schema
        )));
    }
    Ok(e)
}

/// The fields of BYTES (`pack.toml`), with no check of what must be there.
fn read_part(bytes: &[u8]) -> Result<Manifest, PackError> {
    if bytes.len() > MAX_BYTES {
        return Err(plain(format!(
            "pack.toml holds {} bytes; the most is {MAX_BYTES}",
            bytes.len()
        )));
    }
    let text = std::str::from_utf8(bytes).map_err(|e| plain(format!("pack.toml: {e}")))?;
    let de = toml::Deserializer::parse(text)
        .map_err(|e| plain(format!("pack.toml: {}", with_line(text, &e))))?;
    let m: Manifest = serde_path_to_error::deserialize(de).map_err(|e| {
        let path = e.path().to_string();
        let inner = e.into_inner();
        PackError {
            path: (path != ".").then_some(path),
            message: with_line(text, &inner),
        }
    })?;
    Ok(m)
}

/// E's message, after the line of TEXT it points at when it has a place.
fn with_line(text: &str, e: &toml::de::Error) -> String {
    let message = e.message().trim_end();
    match e.span() {
        Some(at) => {
            let line = text[..at.start.min(text.len())].matches('\n').count() + 1;
            format!("line {line}: {message}")
        }
        None => message.to_owned(),
    }
}

/// M when its format is this drgnx's and the files it names are in the pack's folder.
fn checked(m: Manifest) -> Result<Manifest, PackError> {
    if m.schema != SCHEMA {
        return Err(PackError {
            path: Some("schema".into()),
            message: format!("format {} is not one this drgnx reads ({SCHEMA})", m.schema),
        });
    }
    // a name has a fixed room where Hrafn holds it, and it is never cut
    if m.hrafn
        .as_ref()
        .is_some_and(|h| h.lang.len() > MAX_LANG_NAME)
    {
        return Err(PackError {
            path: Some("hrafn.lang".into()),
            message: format!("the language name is longer than {MAX_LANG_NAME} bytes"),
        });
    }
    // files of the pack's own folder: every reader (Hrafn's loader, the worker's launcher) reads them under it
    if let Some(h) = &m.hrafn {
        for (key, v) in [("chunks", &h.chunks), ("tags", &h.tags)] {
            if let Some(p) = v
                && !crate::check::safe_rel(p)
            {
                return Err(PackError {
                    path: Some(format!("hrafn.{key}")),
                    message: format!(
                        "{p:?} is not a path inside the pack's folder (no absolute path, no `..`)"
                    ),
                });
            }
        }
    }
    Ok(m)
}
