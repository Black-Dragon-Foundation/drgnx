//! Other agent CLIs' session files (Claude Code, Codex) read into the hub's transcript entries.
//!
//! None of these formats is a contract (Claude's own documentation says its format changes between versions), so
//! the readers are tolerant: a line they do not know is skipped and counted, never an error, and nothing here
//! panics on any input.  Reading is incremental: [`Reader::feed`] takes the bytes after the last complete line it
//! read, so an appended tail is all that gets parsed again.  No I/O: the hub reads the files (read-only) and feeds
//! the bytes.
//!
//! Entries are JSON objects shaped like the hub's transcript entries (`runstav`'s `Entry`): a `type` (`user`,
//! `agent`, `thought`, `tool`, `notice`, `error`, `compaction`) and the fields its row builder reads (`text`; a tool's
//! `title`, `status`, `content`), plus `at`, the line's time when it has one.

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

mod claude;
mod codex;

/// Which CLI wrote a session file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Claude,
    Codex,
}

/// A program whose conversations the hub reads: what it is, where its files are and how they read. One file for each.
pub trait Program: Sync {
    fn provider(&self) -> Provider;
    /// Its word in ids and rows: `codex`.
    fn word(&self) -> &'static str;
    /// Its name for the user: "Codex".
    fn name(&self) -> &'static str;
    /// The letters of its disc.
    fn sign(&self) -> &'static str;
    /// The service of its own sign-in: who answers when nothing else is set.
    fn own_service(&self) -> &'static str;
    /// The variable that moves the folder of its files ([`Program::root`]).
    fn folder_variable(&self) -> &'static str;
    /// The command that goes on with conversation ID in a terminal, as argv.
    fn command(&self, id: &str) -> Vec<String>;
    /// The folder of its files under HOME, or where a variable that VAR reads moves it.
    fn root(&self, home: &Path, var: &dyn Fn(&str) -> Option<String>) -> PathBuf;
    /// The line types its reader skips on purpose (they hold nothing a transcript shows), as the reader names them.
    /// Anything else skipped, and every unreadable line, counts as unknown ([`Reader::unknown`]).
    fn known_skipped(&self) -> &'static [&'static str];
    /// One line of a conversation's file.
    fn line(&self, rd: &mut Reader, v: &Value);
    /// The folder under its root where it keeps one note for each process that has a session open, as `PID.json`;
    /// none: drgnx cannot see which of its sessions run.
    fn notes(&self) -> Option<&'static str> {
        None
    }
    /// What such a note says; none when it is not in a form that is known.
    fn running(&self, _note: &[u8]) -> Option<Running> {
        None
    }
}

/// A session that a process of a program has open, as the program's own note says. The note counts only while the
/// process of `pid` lives and started at `start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub pid: u32,
    /// The start of the process, as the system counts it; empty: the note names none.
    pub start: String,
    pub session: String,
    pub cwd: Option<String>,
    /// It runs with no terminal of its own.
    pub background: bool,
    pub now: Now,
}

/// What a running session does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Now {
    Works,
    Waits,
    Ready,
    Unknown,
}

/// The name for the user of the service that a file or a setting calls ID.
pub fn service_name(id: &str) -> &str {
    match id {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "openrouter" => "OpenRouter",
        "ollama" => "Ollama on this computer",
        "moonshot" => "Moonshot",
        "deepseek" => "DeepSeek",
        other => other,
    }
}

/// Each program the hub reads. The hub asks this table, never a name.
pub const PROGRAMS: &[&dyn Program] = &[&claude::Claude, &codex::Codex];

impl Provider {
    pub fn program(self) -> &'static dyn Program {
        match self {
            Provider::Claude => &claude::Claude,
            Provider::Codex => &codex::Codex,
        }
    }

    /// Its word in ids and rows: `claude`, `codex`.
    pub fn name(self) -> &'static str {
        self.program().word()
    }

    pub fn from_name(s: &str) -> Option<Provider> {
        PROGRAMS
            .iter()
            .find(|p| p.word() == s)
            .map(|p| p.provider())
    }
}

/// What a session is, as far as its file says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// The CLI's own session id (what its resume command takes).
    pub id: Option<String>,
    /// The directory it ran in.
    pub cwd: Option<String>,
    /// Its title: the one the user gave, else the CLI's summary, else the first prompt's first line.
    pub title: Option<String>,
    pub branch: Option<String>,
    /// RFC 3339 times of its first and last line.
    pub started: Option<String>,
    pub updated: Option<String>,
    /// The user's prompts (tool results are not turns).
    pub turns: u32,
    /// A program started it with no person at it (`claude -p`, an SDK).
    pub by_program: bool,
}

/// A title is at most this many characters.
const TITLE_CHARS: usize = 100;

/// A session file read so far.
pub struct Reader {
    provider: Provider,
    offset: u64,
    entries: Vec<Value>,
    skipped: BTreeMap<String, u64>,
    lines: u64,
    id: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    started: Option<String>,
    updated: Option<String>,
    named: Option<String>,
    summary: Option<String>,
    first_prompt: Option<String>,
    turns: u32,
    by_program: bool,
    services: BTreeSet<String>,
    /// A tool call's id → its entry, for the result that comes later.
    tools: HashMap<String, usize>,
}

/// BYTES read whole as PROVIDER's session file (complete lines only, as [`Reader::feed`]).
pub fn parse(provider: Provider, bytes: &[u8]) -> Reader {
    let mut r = Reader::new(provider);
    r.feed(bytes);
    r
}

/// BYTES as a finished file: a last line without its newline counts too.
pub fn parse_whole(provider: Provider, bytes: &[u8]) -> Reader {
    let mut r = Reader::new(provider);
    let used = r.feed(bytes);
    if used < bytes.len() {
        r.line(&bytes[used..]);
        r.offset = bytes.len() as u64;
    }
    r
}

/// [`Program::known_skipped`] of P.
pub fn known_skipped(p: Provider) -> &'static [&'static str] {
    p.program().known_skipped()
}

fn str_at<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn owned(v: &Value, k: &str) -> Option<String> {
    str_at(v, k).map(str::to_owned)
}

/// The text of CONTENT: a string, or the `text` of each block of a list, one per line.
fn text_in(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.as_str()),
                _ => str_at(b, "text"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// TEXT's first non-blank line, cut to [`TITLE_CHARS`].
fn title_of(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(TITLE_CHARS).collect())
}

impl Reader {
    pub fn new(provider: Provider) -> Self {
        Reader {
            provider,
            offset: 0,
            entries: Vec::new(),
            skipped: BTreeMap::new(),
            lines: 0,
            id: None,
            cwd: None,
            branch: None,
            started: None,
            updated: None,
            named: None,
            summary: None,
            first_prompt: None,
            turns: 0,
            by_program: false,
            services: BTreeSet::new(),
            tools: HashMap::new(),
        }
    }

    /// Read the complete lines of BYTES (the file's bytes from [`Reader::offset`] on); the answer is how many bytes
    /// that was.  A last line without its newline is left for the next feed, which starts with it.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        let mut used = 0;
        while let Some(n) = bytes[used..].iter().position(|&b| b == b'\n') {
            self.line(&bytes[used..used + n]);
            used += n + 1;
        }
        self.offset += used as u64;
        used
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn entries(&self) -> &[Value] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<Value> {
        self.entries
    }

    /// The bytes read so far: where the next feed starts in the file.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The lines skipped, by their type (`unreadable` for a line that is no JSON object).
    pub fn skipped(&self) -> &BTreeMap<String, u64> {
        &self.skipped
    }

    /// The lines read so far (blank lines not counted).
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// The lines read whose type this crate has never heard of: the skipped ones except the types [`known_skipped`]
    /// ignores on purpose, and the unreadable ones.  A rising share means the CLI changed its format.
    pub fn unknown(&self) -> u64 {
        let known = known_skipped(self.provider);
        self.skipped
            .iter()
            .filter(|(what, _)| !known.contains(&what.as_str()))
            .map(|(_, n)| n)
            .sum()
    }

    pub fn meta(&self) -> Meta {
        Meta {
            id: self.id.clone(),
            cwd: self.cwd.clone(),
            title: self
                .named
                .clone()
                .or_else(|| self.summary.clone())
                .or_else(|| self.first_prompt.clone()),
            branch: self.branch.clone(),
            started: self.started.clone(),
            updated: self.updated.clone(),
            turns: self.turns,
            by_program: self.by_program,
        }
    }

    /// Who answered, as far as the lines read say.
    pub fn services(&self) -> &BTreeSet<String> {
        &self.services
    }

    fn served(&mut self, who: &str) {
        if !self.services.contains(who) {
            self.services.insert(who.to_owned());
        }
    }

    fn skip(&mut self, what: &str) {
        *self.skipped.entry(what.to_owned()).or_default() += 1;
    }

    fn stamp(&mut self, at: Option<&str>) {
        if let Some(t) = at {
            if self.started.is_none() {
                self.started = Some(t.to_owned());
            }
            self.updated = Some(t.to_owned());
        }
    }

    fn push(&mut self, kind: &str, at: Option<&str>, fields: Value) -> usize {
        let mut m = match fields {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        m.insert("type".into(), kind.into());
        if let Some(t) = at {
            m.insert("at".into(), t.into());
        }
        self.entries.push(Value::Object(m));
        self.entries.len() - 1
    }

    fn prompt(&mut self, text: &str, at: Option<&str>) {
        self.turns += 1;
        if self.first_prompt.is_none() {
            self.first_prompt = title_of(text);
        }
        self.push("user", at, json!({"text": text}));
    }

    fn tool(&mut self, id: Option<&str>, at: Option<&str>, fields: Value) {
        let i = self.push("tool", at, fields);
        if let Some(id) = id {
            self.tools.insert(id.to_owned(), i);
        }
    }

    fn tool_done(&mut self, id: &str, failed: bool, output: String) {
        if let Some(e) = self.tools.get(id).and_then(|&i| self.entries.get_mut(i)) {
            e["status"] = (if failed { "failed" } else { "completed" }).into();
            e["content"] = output.into();
        }
    }

    fn line(&mut self, raw: &[u8]) {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        self.lines += 1;
        match serde_json::from_slice::<Value>(raw) {
            Ok(v @ Value::Object(_)) => self.provider.program().line(self, &v),
            _ => self.skip("unreadable"),
        }
    }
}
