//! skipan (*skipan*, arrangement, order): the one settings schema (docs/develop/standards/settings.md).
//!
//! A setting is defined once, with a [`Kind`], a default and a doc. Its value comes from the stack of [`Level`]s,
//! the most specific last: built-in, setup, user, machine, project, project-local, override, stream, language,
//! document, pane. Any value answers "why do I have this?" with its [`Provenance`]: the level and, for a file, the
//! file and line. The user, machine, project and project-local levels live in TOML files (written only through
//! [`Settings::set`], which edits the file keeping its comments and replaces it atomically through eitri); the others
//! live in memory, keyed by the project, stream, language, document or pane they belong to.
//!
//! The project, project-local and override levels are scoped by project id, so one hub serves many projects at once.
//! A level can be restricted ([`Settings::restrict`]): a repository's file may not set a key that changes trust.
//!
//! A command reads one [`SettingsSnapshot`]: a reload or a `set` while it runs never changes what it sees.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use serde_json::Value;

mod facts;
mod file;
mod shipped;
mod theme;
mod wire;
pub use facts::{FactKind, Facts, GROUPS, Reach};
use file::FileSpec;
pub use file::{inside, parse_toml};
pub use shipped::define_shipped;
pub use theme::{THEME_KEY, ThemeSwitch};

/// The user's settings file, in the config folder: the hub writes it, the editor reads it.
pub const USER_FILE: &str = "settings.toml";

/// The machine's settings file, in the config folder.
pub const MACHINE_FILE: &str = "machine.toml";

/// A repository's shared settings file, under its worktree.
pub const PROJECT_FILE: &str = ".drgnx/settings.toml";

/// The tag of an override that applies to every project.
pub const GLOBAL: &str = "*";

/// A level of the stack, the least specific first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Level {
    BuiltIn,
    /// A setup's `settings.toml`: empty until the setups hub lands.
    Setup,
    User,
    Machine,
    /// The repository's `.drgnx/settings.toml`, committed.
    Project,
    /// The user's private file for one project, outside the repository.
    ProjectLocal,
    /// What the editor holds for this session (in memory).
    Override,
    Stream,
    Language,
    Document,
    Pane,
}

impl Level {
    pub const ALL: [Level; 11] = [
        Level::BuiltIn,
        Level::Setup,
        Level::User,
        Level::Machine,
        Level::Project,
        Level::ProjectLocal,
        Level::Override,
        Level::Stream,
        Level::Language,
        Level::Document,
        Level::Pane,
    ];

    /// The WIT name of the level (`built-in`, `setup`, `user`, `project-local`, `override`, …).
    pub fn name(self) -> &'static str {
        match self {
            Level::BuiltIn => "built-in",
            Level::Setup => "setup",
            Level::User => "user",
            Level::Machine => "machine",
            Level::Project => "project",
            Level::ProjectLocal => "project-local",
            Level::Override => "override",
            Level::Stream => "stream",
            Level::Language => "language",
            Level::Document => "document",
            Level::Pane => "pane",
        }
    }

    pub fn from_name(name: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.name() == name)
    }

    /// Whether the level can live in a file: user, machine, project and project-local.
    pub fn is_file(self) -> bool {
        matches!(
            self,
            Level::User | Level::Machine | Level::Project | Level::ProjectLocal
        )
    }

    /// Whether the level is one of a project: project, project-local and override.
    pub fn is_project(self) -> bool {
        matches!(self, Level::Project | Level::ProjectLocal | Level::Override)
    }

    /// Whether a value at this level belongs to one stream, language, document or pane.
    pub fn is_scoped(self) -> bool {
        matches!(
            self,
            Level::Stream | Level::Language | Level::Document | Level::Pane
        )
    }

    /// Whether a value at this level is stored under an id (a project, stream, language, document or pane).
    fn takes_id(self) -> bool {
        self.is_scoped() || self.is_project()
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What a setting holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Bool,
    Int,
    Float,
    Str,
    /// A list of strings.
    List,
    /// Any TOML value (a table, a list of tables, …), checked by the decoder of its definition.
    Value,
}

impl Kind {
    /// V as this kind's value (an integer is a float where a float is wanted), or None.
    fn fit(self, v: &Value) -> Option<Value> {
        match (self, v) {
            (Kind::Bool, Value::Bool(_)) | (Kind::Str, Value::String(_)) => Some(v.clone()),
            (Kind::Int, Value::Number(n)) if n.is_i64() => Some(v.clone()),
            (Kind::Float, Value::Number(n)) => n.as_f64().map(Value::from),
            (Kind::List, Value::Array(a)) if a.iter().all(Value::is_string) => Some(v.clone()),
            // null is the value of a setting that holds "none"; a file cannot write it, an override can
            (Kind::Value, v) => Some(v.clone()),
            _ => None,
        }
    }
}

/// How the levels' values of one setting combine.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Merge {
    /// The most specific level's value replaces the whole value, lists and tables included.
    #[default]
    Replace,
    /// For a set-like list: the levels' items are joined, and a level drops an item of a lower one with a
    /// `KEY-remove` list beside the key.
    Union,
    /// As `Replace`, but the value of the repository's file ([`Level::Project`]) is joined with the one below it: a
    /// repository can make the user's value stricter, and never less strict.
    Narrow(Narrow),
}

/// The join of a [`Merge::Narrow`] setting: the repository's value, then the one below it (the user's), give the value for
/// the project. The definer knows what stricter is for its key.
#[derive(Clone, Copy, Debug)]
pub struct Narrow(pub fn(&Value, &Value) -> Value);

impl PartialEq for Narrow {
    fn eq(&self, other: &Narrow) -> bool {
        std::ptr::fn_addr_eq(self.0, other.0)
    }
}

impl Eq for Narrow {}

/// What a bad entry in a file does to its setting.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum OnError {
    /// The entry is skipped: the level below shows.
    #[default]
    Strict,
    /// The entry that was good before the file changed stays.
    LastGood,
}

/// A rule on a level (see [`Settings::restrict`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Rule {
    /// The key may not be set at this level.
    Deny(String),
    /// The key holds a path (or a list of paths) that must stay inside the project root, after `..` and links.
    InsideProject(String),
}

/// A check of a setting's value that the definer registers (for [`Kind::Value`] mostly): `Err` refuses the value.
pub type Decoder = Arc<dyn Fn(&Value) -> villa::Result<()> + Send + Sync>;

/// What a definition adds to its key, kind and default.
#[derive(Clone, Default)]
pub struct Options {
    pub merge: Merge,
    pub on_error: OnError,
    /// Run on every value read from a file or set, after the kind fits.
    pub decoder: Option<Decoder>,
}

/// A Rust type a setting is read as.
pub trait SettingValue: Sized {
    fn from_value(v: &Value) -> Option<Self>;
}

impl SettingValue for bool {
    fn from_value(v: &Value) -> Option<Self> {
        v.as_bool()
    }
}

impl SettingValue for i64 {
    fn from_value(v: &Value) -> Option<Self> {
        v.as_i64()
    }
}

impl SettingValue for f64 {
    fn from_value(v: &Value) -> Option<Self> {
        v.as_f64()
    }
}

impl SettingValue for String {
    fn from_value(v: &Value) -> Option<Self> {
        v.as_str().map(str::to_string)
    }
}

impl SettingValue for Vec<String> {
    fn from_value(v: &Value) -> Option<Self> {
        v.as_array()?
            .iter()
            .map(|s| s.as_str().map(str::to_string))
            .collect()
    }
}

/// Where a value was set.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Source {
    /// The definition's default.
    Default,
    /// A line of a settings file.
    File { path: PathBuf, line: u32 },
    /// A line of a file of a setup, pinned at a commit.
    Setup {
        name: String,
        commit: String,
        path: String,
        line: u32,
    },
    /// An extension's override.
    Extension(String),
    /// What the editor holds for the session; SOURCE says who asked (the user, an extension, an agent).
    Override { source: String },
    /// Set by code at run time, for a level that has no file.
    Runtime,
}

/// Why a setting has its value: the level it came from, and where.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Provenance {
    pub level: Level,
    pub source: Source,
}

impl fmt::Display for Provenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Source::Default => write!(f, "{} default", self.level),
            Source::File { path, line } => write!(f, "{} {}:{line}", self.level, path.display()),
            Source::Setup {
                name,
                commit,
                path,
                line,
            } => write!(f, "{} {name}@{commit} {path}:{line}", self.level),
            Source::Extension(id) => write!(f, "{} by extension {id}", self.level),
            Source::Override { source } => write!(f, "{} (editor: {source})", self.level),
            Source::Runtime => write!(f, "{} (set in this session)", self.level),
        }
    }
}

/// What the scoped levels are read for: the project, stream, language, document and pane the caller is in.
#[derive(Clone, Default, Debug)]
pub struct Scope {
    pub project: Option<String>,
    pub stream: Option<String>,
    pub language: Option<String>,
    pub document: Option<String>,
    pub pane: Option<String>,
}

impl Scope {
    /// The tags to look at for LEVEL, the first the most specific. A level with no id for this scope has none.
    fn tags(&self, level: Level) -> [Option<&str>; 2] {
        match level {
            Level::Stream => [self.stream.as_deref(), None],
            Level::Language => [self.language.as_deref(), None],
            Level::Document => [self.document.as_deref(), None],
            Level::Pane => [self.pane.as_deref(), None],
            Level::Project | Level::ProjectLocal => [self.project.as_deref(), None],
            Level::Override => [self.project.as_deref(), Some(GLOBAL)],
            _ => [Some(""), None],
        }
    }
}

#[derive(Clone)]
struct Def {
    kind: Kind,
    default: Value,
    merge: Merge,
    on_error: OnError,
    decoder: Option<Decoder>,
    /// What the key says about itself, for the settings page.
    facts: Option<Arc<Facts>>,
}

impl Def {
    fn fit(&self, v: &Value) -> Option<Value> {
        self.kind.fit(v)
    }

    fn decode(&self, v: &Value) -> villa::Result<()> {
        match &self.decoder {
            Some(d) => d(v),
            None => Ok(()),
        }
    }
}

#[derive(Clone)]
struct Entry {
    value: Value,
    source: Source,
    /// The items this level drops from the lower levels (a `union` setting).
    remove: Vec<Value>,
}

/// What the last read of one file did not take in.
#[derive(Clone, PartialEq, Eq)]
enum Unread {
    /// The whole file, and why: its level stays as it was.
    File { why: String, path: Option<String> },
    /// These keys, each with its problem and the line of its entry; the rest of the file stands.
    Keys {
        keys: BTreeMap<String, String>,
        lines: BTreeMap<String, u32>,
        path: Option<String>,
    },
}

/// One consistent view of every setting: it never changes after it is made.
#[derive(Clone, Default)]
pub struct SettingsSnapshot {
    defs: BTreeMap<String, Def>,
    /// (key, level, tag): the tag is the id of a scoped or project level (`*` for a global override), else empty
    entries: BTreeMap<(String, Level, String), Entry>,
    /// (level, tag) of each file that the last read did not take in whole.
    unread: BTreeMap<(Level, String), Unread>,
    generation: u64,
}

impl SettingsSnapshot {
    /// Every defined key.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.defs.keys().map(String::as_str)
    }

    /// The ids of the projects that have a value at the `project` or the `project-local` level.
    pub fn project_ids(&self) -> BTreeSet<String> {
        self.entries
            .keys()
            .filter(|(_, level, tag)| {
                matches!(level, Level::Project | Level::ProjectLocal) && !tag.is_empty()
            })
            .map(|(_, _, tag)| tag.clone())
            .collect()
    }

    /// How many times the settings changed before this snapshot.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn def(&self, key: &str) -> villa::Result<&Def> {
        self.defs
            .get(key)
            .ok_or_else(|| villa::Error::not_found(format!("There is no setting `{key}`.")))
    }

    fn entry(&self, key: &str, level: Level, tag: &str) -> Option<&Entry> {
        self.entries.get(&(key.to_string(), level, tag.to_string()))
    }

    fn resolve(&self, key: &str, scope: &Scope) -> villa::Result<(Value, Provenance)> {
        let def = self.def(key)?;
        if def.merge == Merge::Union {
            return Ok(self.resolve_union(key, def, scope));
        }
        let (value, from) = self.most_specific(key, def, scope, None);
        if let Merge::Narrow(join) = def.merge
            && from.level == Level::Project
        {
            let (below, _) = self.most_specific(key, def, scope, Some(Level::Project));
            return Ok((join.0(value, below), from));
        }
        Ok((value.clone(), from))
    }

    /// The value of the most specific level that has one, of the levels under UNDER when it is given.
    fn most_specific<'a>(
        &'a self,
        key: &str,
        def: &'a Def,
        scope: &Scope,
        under: Option<Level>,
    ) -> (&'a Value, Provenance) {
        for level in Level::ALL.into_iter().rev() {
            if level == Level::BuiltIn {
                break;
            }
            if under.is_some_and(|under| level >= under) {
                continue;
            }
            for tag in scope.tags(level).into_iter().flatten() {
                if let Some(e) = self.entry(key, level, tag) {
                    return (
                        &e.value,
                        Provenance {
                            level,
                            source: e.source.clone(),
                        },
                    );
                }
            }
        }
        (
            &def.default,
            Provenance {
                level: Level::BuiltIn,
                source: Source::Default,
            },
        )
    }

    /// The levels' lists joined from the least specific up: each level first drops what it removes, then adds its
    /// items that are not there yet. The provenance is the most specific level that took part.
    fn resolve_union(&self, key: &str, def: &Def, scope: &Scope) -> (Value, Provenance) {
        let mut items: Vec<Value> = def.default.as_array().cloned().unwrap_or_default();
        let mut prov = Provenance {
            level: Level::BuiltIn,
            source: Source::Default,
        };
        for level in Level::ALL.into_iter().skip(1) {
            for tag in scope.tags(level).into_iter().rev().flatten() {
                let Some(e) = self.entry(key, level, tag) else {
                    continue;
                };
                items.retain(|i| !e.remove.contains(i));
                for i in e.value.as_array().into_iter().flatten() {
                    if !items.contains(i) {
                        items.push(i.clone());
                    }
                }
                prov = Provenance {
                    level,
                    source: e.source.clone(),
                };
            }
        }
        (Value::Array(items), prov)
    }

    /// The setting as T, outside any project, stream, language, document or pane.
    pub fn get<T: SettingValue>(&self, key: &str) -> villa::Result<T> {
        self.get_in(key, &Scope::default())
    }

    /// The setting as T, for SCOPE.
    pub fn get_in<T: SettingValue>(&self, key: &str, scope: &Scope) -> villa::Result<T> {
        let (v, _) = self.resolve(key, scope)?;
        T::from_value(&v).ok_or_else(|| {
            villa::Error::invalid(format!("The setting `{key}` is not of that type."))
        })
    }

    /// The setting's value as JSON.
    pub fn value_in(&self, key: &str, scope: &Scope) -> villa::Result<Value> {
        Ok(self.resolve(key, scope)?.0)
    }

    /// Why the setting has its value.
    pub fn provenance(&self, key: &str) -> villa::Result<Provenance> {
        Ok(self.resolve(key, &Scope::default())?.1)
    }

    pub fn provenance_in(&self, key: &str, scope: &Scope) -> villa::Result<Provenance> {
        Ok(self.resolve(key, scope)?.1)
    }

    /// Where the setting's value for SCOPE comes from, the most specific one first: two when a repository's value is joined
    /// with one below it ([`Merge::Narrow`]).
    pub fn sources_in(&self, key: &str, scope: &Scope) -> villa::Result<Vec<Provenance>> {
        let def = self.def(key)?;
        let from = self.resolve(key, scope)?.1;
        let below = match def.merge {
            Merge::Narrow(_) if from.level == Level::Project => {
                Some(self.most_specific(key, def, scope, Some(Level::Project)).1)
            }
            _ => None,
        };
        // the shipped value says nothing: the repository's stands as it is
        let below = below.filter(|p| p.level != Level::BuiltIn);
        Ok(std::iter::once(from).chain(below).collect())
    }

    /// What each level says of KEY for SCOPE, the most specific first; the definition's default is last. A union
    /// setting's levels are each their own list here.
    pub fn levels_in(&self, key: &str, scope: &Scope) -> villa::Result<Vec<(Value, Provenance)>> {
        let def = self.def(key)?;
        let mut out = Vec::new();
        for level in Level::ALL.into_iter().rev() {
            if level == Level::BuiltIn {
                break;
            }
            for tag in scope.tags(level).into_iter().flatten() {
                if let Some(e) = self.entry(key, level, tag) {
                    out.push((
                        e.value.clone(),
                        Provenance {
                            level,
                            source: e.source.clone(),
                        },
                    ));
                }
            }
        }
        out.push((
            def.default.clone(),
            Provenance {
                level: Level::BuiltIn,
                source: Source::Default,
            },
        ));
        Ok(out)
    }

    /// The files of SCOPE's levels that the last read refused: the level, the file and why.
    pub fn unread_files(&self, scope: &Scope) -> Vec<(Level, String, String)> {
        let mut out = Vec::new();
        for level in Level::ALL {
            for tag in scope.tags(level).into_iter().flatten() {
                if let Some(Unread::File { why, path }) = self.unread.get(&(level, tag.to_string()))
                {
                    out.push((level, path.clone().unwrap_or_default(), why.clone()));
                }
            }
        }
        out
    }

    /// The level whose file can say another value of KEY for SCOPE than the value here, and why: the last read refused
    /// the file, or its entry of KEY. None when no such file can change the value (a more specific level holds it, or
    /// every file was read). For a reader that must not go on with a fallback.
    pub fn unread_in(&self, key: &str, scope: &Scope) -> Option<(Level, &str)> {
        self.unread_note(key, scope)
            .map(|(level, why, _, _)| (level, why))
    }

    /// Where the file of [`SettingsSnapshot::unread_in`] is, and the line of KEY's entry, each when it is known.
    pub fn unread_place(&self, key: &str, scope: &Scope) -> Option<(Level, &str, Option<u32>)> {
        let (level, _, path, line) = self.unread_note(key, scope)?;
        Some((level, path?, line))
    }

    fn unread_note(
        &self,
        key: &str,
        scope: &Scope,
    ) -> Option<(Level, &str, Option<&str>, Option<u32>)> {
        let def = self.defs.get(key)?;
        for level in Level::ALL.into_iter().rev() {
            if level == Level::BuiltIn {
                break;
            }
            for tag in scope.tags(level).into_iter().flatten() {
                let problem = match self.unread.get(&(level, tag.to_string())) {
                    Some(Unread::File { why, path }) => Some((why, path, None)),
                    Some(Unread::Keys { keys, lines, path }) => keys
                        .get(key)
                        .map(|why| (why, path, lines.get(key).copied())),
                    None => None,
                };
                if let Some((why, path, line)) = problem {
                    return Some((level, why, path.as_deref(), line));
                }
                // this value holds, whatever a file below says; a union takes every level, and a repository's value that is
                // joined takes the one below it
                let holds = match def.merge {
                    Merge::Replace => true,
                    Merge::Union => false,
                    Merge::Narrow(_) => level != Level::Project,
                };
                if holds && self.entry(key, level, tag).is_some() {
                    return None;
                }
            }
        }
        None
    }

    /// Note what the read of the file of LEVEL and TAG refused, in place of what an earlier read did.
    fn note_unread(&mut self, level: Level, tag: &str, unread: Unread) {
        let at = (level, tag.to_string());
        if matches!(&unread, Unread::Keys { keys, .. } if keys.is_empty()) {
            self.unread.remove(&at);
        } else {
            self.unread.insert(at, unread);
        }
    }

    /// What a bad entry of the setting does (the hub keeps the last good value of a [`OnError::LastGood`] key).
    pub fn on_error(&self, key: &str) -> villa::Result<OnError> {
        Ok(self.def(key)?.on_error)
    }
}

/// A setting changed: what a watcher is told.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Changed {
    pub key: String,
    pub generation: u64,
}

/// How the bytes of a settings file are read: its bytes, or none for a file that is not there. A level's reader
/// replaces the default one ([`Settings::read_files_with`]), so the owner can check a file its own way. It runs in
/// [`Settings::reload`], with that call's blocking token.
///
/// An error of the kind [`villa::Kind::Unavailable`] says "not now" (a program is writing the file): a reload leaves the
/// level as it was, with no problem, and names the file in [`Reloaded::waits`]. Any other error is a problem of the file.
pub type FileReader =
    Arc<dyn Fn(&saman::Blocking, &Path) -> villa::Result<Option<Vec<u8>>> + Send + Sync>;

/// What a [`Settings::reload_all`] found.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Reloaded {
    /// Each file that could not be read, each entry that could not be read, and each entry a restriction skipped.
    pub problems: Vec<String>,
    /// The files that their reader could not give now ([`FileReader`]): nothing of them was taken.
    pub waits: Vec<PathBuf>,
}

struct Inner {
    cur: Arc<SettingsSnapshot>,
    readers: BTreeMap<Level, FileReader>,
    /// Keys no definition names are skipped without a problem (a file shared with another reader of it).
    lenient: bool,
    /// (level, tag): the tag is the project id of a project level, else empty
    files: BTreeMap<(Level, String), FileSpec>,
    rules: BTreeMap<Level, Vec<Rule>>,
    watchers: Vec<Sender<Changed>>,
}

/// The settings: share it by reference; every method takes `&self`.
pub struct Settings {
    inner: Mutex<Inner>,
    /// One file step at a time: a `set` (its file's read, edit, write and commit) and a `reload` (its reads and
    /// commit) each hold the turn for the whole step, so two of them never cross. `inner` is locked only for short
    /// copies and commits, never across a file step; a commit applies its change to `cur` as it is then, so a writer
    /// that does no file step (a define, a seed, a clear) is never lost.
    turn: saman::Serial,
}

impl Default for Settings {
    fn default() -> Self {
        Settings::new()
    }
}

fn fs_error(path: &Path, e: eitri::FsError) -> villa::Error {
    let kind = match &e {
        eitri::FsError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
            villa::Kind::NotFound
        }
        eitri::FsError::TooLarge { .. } => villa::Kind::Invalid,
        eitri::FsError::Link { .. } | eitri::FsError::Escapes | eitri::FsError::NotRegular => {
            villa::Kind::Refused
        }
        _ => villa::Kind::Io,
    };
    villa::Error::new(
        kind,
        format!("The settings file {} could not be used.", path.display()),
    )
    .with_detail(e.to_string())
}

/// PATH's bytes as a level with no reader of its own is read: a link is refused, and so is a file over 1 MiB.
pub fn read_file(b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
    use std::os::fd::AsFd;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(villa::Error::invalid("A settings path names no file.")
            .with_detail(path.display().to_string()));
    };
    let dir = match eitri::open_path(b, parent, eitri::Kind::Dir) {
        Ok(d) => d,
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fs_error(path, e)),
    };
    match eitri::read_regular(b, dir.fd.as_fd(), Path::new(name), 1 << 20) {
        Ok(b) => Ok(Some(b)),
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fs_error(path, e)),
    }
}

/// PATH's bytes, with a link followed: the reader of the user's own levels, whose files can be links (a dotfiles
/// repository). Anything that is not a regular file, a file over 1 MiB and one that another user owns are refused.
pub fn read_own(b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
    let real = own_target(b, path)?;
    read_file(b, &real)
}

/// The file that PATH stands for: itself, or the target of the link in it, which has to be of the link's owner.
fn own_target(b: &saman::Blocking, path: &Path) -> villa::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let link = path
        .ancestors()
        .filter_map(|p| eitri::fs::symlink_metadata(b, p).ok())
        .find(|m| m.file_type().is_symlink());
    let Some(link) = link else {
        return Ok(path.to_path_buf());
    };
    let refused = |why: &str| {
        Err(villa::Error::refused(format!(
            "The settings file {} is a link {why}: nothing is changed.",
            path.display()
        )))
    };
    let real = match eitri::fs::canonicalize(b, path) {
        Ok(real) => real,
        // the folder is linked and the file is not there yet
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return refused("to no file");
            };
            if eitri::fs::symlink_metadata(b, path).is_ok() {
                return refused("to a file that is not there");
            }
            match eitri::fs::canonicalize(b, parent) {
                Ok(parent) => return Ok(parent.join(name)),
                Err(_) => return refused("to a folder that is not there"),
            }
        }
        Err(_) => return refused("that cannot be followed"),
    };
    match eitri::fs::metadata(b, &real) {
        Ok(m) if m.uid() != link.uid() => refused("to a file of another user"),
        Ok(_) => Ok(real),
        Err(_) => refused("to a file that cannot be looked at"),
    }
}

/// TEXT in place of the file of LEVEL at PATH. At the user's own levels a link stays and its target changes; a target
/// that is not writable is refused. The repository's level replaces a link and never follows it.
fn replace(b: &saman::Blocking, level: Level, path: &Path, text: &str) -> villa::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let real = if level == Level::Project {
        path.to_path_buf()
    } else {
        own_target(b, path)?
    };
    if real != path
        && eitri::fs::metadata(b, &real).is_ok_and(|m| m.permissions().mode() & 0o200 == 0)
    {
        return Err(villa::Error::refused(format!(
            "The settings file {} is a link to a file that is not writable: nothing is changed.",
            path.display()
        )));
    }
    eitri::replace_file(b, &real, text.as_bytes()).map_err(|e| fs_error(path, e))
}

/// The file's text, or empty for a file that is not there yet.
fn read_text(
    b: &saman::Blocking,
    reader: Option<&FileReader>,
    path: &Path,
) -> villa::Result<String> {
    let bytes = match reader {
        Some(r) => r(b, path)?,
        None => read_file(b, path)?,
    };
    match bytes {
        Some(b) => String::from_utf8(b).map_err(|_| {
            villa::Error::invalid(format!(
                "The settings file {} is not UTF-8.",
                path.display()
            ))
        }),
        None => Ok(String::new()),
    }
}

impl Settings {
    pub fn new() -> Settings {
        Settings {
            inner: Mutex::new(Inner {
                cur: Arc::new(SettingsSnapshot::default()),
                readers: BTreeMap::new(),
                lenient: false,
                files: BTreeMap::new(),
                rules: BTreeMap::new(),
                watchers: Vec::new(),
            }),
            turn: saman::Serial::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        saman::lock(&self.inner)
    }

    /// Define a setting: its key, kind and default. The default must fit the kind.
    pub fn define(&self, key: &str, kind: Kind, default: Value) -> villa::Result<()> {
        self.define_with(key, kind, default, Options::default())
    }

    /// Define a setting with its merge mode, its error mode and its decoder. A `Union` setting is a list.
    pub fn define_with(
        &self,
        key: &str,
        kind: Kind,
        default: Value,
        options: Options,
    ) -> villa::Result<()> {
        let Some(default) = kind.fit(&default) else {
            return Err(villa::Error::invalid(format!(
                "The default of `{key}` does not fit its kind."
            )));
        };
        if options.merge == Merge::Union && !default.is_array() {
            return Err(villa::Error::invalid(format!(
                "The setting `{key}` is merged as a union, so it must be a list."
            )));
        }
        if let Some(d) = &options.decoder {
            d(&default).map_err(|e| {
                villa::Error::invalid(format!("The default of `{key}` is refused by its decoder."))
                    .with_detail(e.to_string())
            })?;
        }
        let mut g = self.lock();
        if g.cur.defs.contains_key(key) {
            return Err(villa::Error::conflict(format!(
                "The setting `{key}` is already defined."
            )));
        }
        let mut next = (*g.cur).clone();
        next.defs.insert(
            key.to_string(),
            Def {
                kind,
                default,
                merge: options.merge,
                on_error: options.on_error,
                decoder: options.decoder,
                facts: None,
            },
        );
        g.cur = Arc::new(next);
        Ok(())
    }

    /// What KEY says about itself from now on. A key that is not defined is refused.
    pub fn set_facts(&self, key: &str, facts: Facts) -> villa::Result<()> {
        let mut g = self.lock();
        let mut next = (*g.cur).clone();
        let Some(def) = next.defs.get_mut(key) else {
            return Err(villa::Error::not_found(format!(
                "The setting `{key}` is not defined."
            )));
        };
        def.facts = Some(Arc::new(facts));
        g.cur = Arc::new(next);
        Ok(())
    }

    /// What KEY says about itself (none: a key with no facts, or no such key).
    pub fn facts(&self, key: &str) -> Option<Arc<Facts>> {
        self.lock().cur.defs.get(key)?.facts.clone()
    }

    /// Where the file of LEVEL is (user or machine). It is read by [`Settings::reload`] and written by `set`. A
    /// project level has one file per project: [`Settings::attach_project`].
    pub fn attach(&self, level: Level, path: impl Into<PathBuf>) -> villa::Result<()> {
        match level {
            Level::User | Level::Machine => {}
            Level::Setup => {
                return Err(villa::Error::refused(
                    "The setup level stays empty until the setups hub lands.",
                ));
            }
            Level::Project | Level::ProjectLocal => {
                return Err(villa::Error::invalid(format!(
                    "The {level} level has one file per project: use attach_project."
                )));
            }
            _ => {
                return Err(villa::Error::invalid(format!(
                    "The {level} level has no file."
                )));
            }
        }
        self.lock().files.insert(
            (level, String::new()),
            FileSpec {
                path: path.into(),
                root: None,
            },
        );
        Ok(())
    }

    /// Where the file of a project level is for the project PROJECT (the project id), whose root is ROOT (the
    /// base of an `InsideProject` rule).
    pub fn attach_project(
        &self,
        level: Level,
        project: &str,
        root: impl Into<PathBuf>,
        path: impl Into<PathBuf>,
    ) -> villa::Result<()> {
        if !matches!(level, Level::Project | Level::ProjectLocal) {
            return Err(villa::Error::invalid(format!(
                "The {level} level is not a project's file."
            )));
        }
        check_id(project)?;
        self.lock().files.insert(
            (level, project.to_string()),
            FileSpec {
                path: path.into(),
                root: Some(root.into()),
            },
        );
        Ok(())
    }

    /// Restrict LEVEL: its rules replace the ones it had. A rule's key need not be defined yet. On load, a denied key
    /// is skipped and a path that leaves the project is skipped, one problem each; `set` refuses both.
    pub fn restrict(&self, level: Level, rules: Vec<Rule>) -> villa::Result<()> {
        if !level.is_file() && level != Level::Setup {
            return Err(villa::Error::invalid(format!(
                "The {level} level is the user's own: it is not restricted."
            )));
        }
        self.lock().rules.insert(level, rules);
        Ok(())
    }

    /// Read the files of LEVEL with READER instead of the default reader (one reader for every file of the level, a
    /// project's included). `set` reads through it too, so a file the reader refuses is not edited either.
    pub fn read_files_with(&self, level: Level, reader: FileReader) {
        self.lock().readers.insert(level, reader);
    }

    /// Skip a key no definition names without a problem: the hub reads only its own settings out of files the editor
    /// reads too.
    pub fn skip_unknown_keys(&self) {
        self.lock().lenient = true;
    }

    /// Put VALUE for KEY at the file level LEVEL (the project's tag TAG, empty for user and machine) as if it had been
    /// read from the file, at no line: what the owner kept from an earlier run. A [`OnError::LastGood`] key keeps it
    /// when the file's entry is bad on the first read. Nothing is written.
    pub fn seed(&self, key: &str, value: Value, level: Level, tag: &str) -> villa::Result<()> {
        if !level.is_file() {
            return Err(villa::Error::invalid(format!(
                "The {level} level has no file."
            )));
        }
        let mut g = self.lock();
        let Some(def) = g.cur.defs.get(key) else {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        };
        let Some(value) = def.fit(&value) else {
            return Err(villa::Error::invalid(format!(
                "The value does not fit the setting `{key}`."
            )));
        };
        let mut next = (*g.cur).clone();
        next.entries.insert(
            (key.to_string(), level, tag.to_string()),
            Entry {
                value,
                source: Source::Runtime,
                remove: Vec::new(),
            },
        );
        g.cur = Arc::new(next);
        Ok(())
    }

    /// The settings as they are now. Hold it for a command: nothing changes it.
    pub fn snapshot(&self) -> Arc<SettingsSnapshot> {
        Arc::clone(&self.lock().cur)
    }

    pub fn get<T: SettingValue>(&self, key: &str) -> villa::Result<T> {
        self.snapshot().get(key)
    }

    pub fn provenance(&self, key: &str) -> villa::Result<Provenance> {
        self.snapshot().provenance(key)
    }

    /// Whether KEY is a defined setting.
    pub fn is_defined(&self, key: &str) -> bool {
        self.snapshot().def(key).is_ok()
    }

    /// Changes are announced here; the receiver never blocks the sender.
    pub fn watch(&self) -> Receiver<Changed> {
        let (tx, rx) = channel();
        self.lock().watchers.push(tx);
        rx
    }

    fn announce(inner: &mut Inner, keys: Vec<String>, generation: u64) {
        inner.watchers.retain(|w| {
            keys.iter().all(|k| {
                w.send(Changed {
                    key: k.clone(),
                    generation,
                })
                .is_ok()
            })
        });
    }

    /// Set KEY at LEVEL (user or machine: the file, atomically; built-in and setup are refused). A level of a project,
    /// stream, language, document or pane is set with [`Settings::set_scoped`], an override with
    /// [`Settings::set_override`].
    pub fn set(
        &self,
        b: &saman::Blocking,
        key: &str,
        value: Value,
        level: Level,
    ) -> villa::Result<()> {
        if level.takes_id() {
            return Err(villa::Error::invalid(format!(
                "The {level} level needs the id it applies to: use {}.",
                if level == Level::Override {
                    "set_override"
                } else {
                    "set_scoped"
                }
            )));
        }
        self.set_at(b, key, value, level, "", Source::Runtime)
    }

    /// Remove KEY from the file of LEVEL (user or machine) and whether it was there: the value then comes from the
    /// levels below. A key that is not in the file writes nothing.
    pub fn unset(&self, b: &saman::Blocking, key: &str, level: Level) -> villa::Result<bool> {
        if level.takes_id() {
            return Err(villa::Error::invalid(format!(
                "The {level} level needs the id it applies to: use unset_scoped."
            )));
        }
        self.unset_at(b, key, level, "")
    }

    /// [`Settings::unset`] for a level of a project, for the project SCOPE_ID.
    pub fn unset_scoped(
        &self,
        b: &saman::Blocking,
        key: &str,
        level: Level,
        scope_id: &str,
    ) -> villa::Result<bool> {
        if !level.takes_id() || level == Level::Override {
            return Err(villa::Error::invalid(format!(
                "The {level} level takes no scope id here."
            )));
        }
        check_id(scope_id)?;
        self.unset_at(b, key, level, scope_id)
    }

    fn unset_at(
        &self,
        b: &saman::Blocking,
        key: &str,
        level: Level,
        tag: &str,
    ) -> villa::Result<bool> {
        if !level.is_file() {
            return Err(villa::Error::invalid(format!(
                "The {level} level has no file to remove a key from."
            )));
        }
        // one turn, as a set has
        let _turn = self.turn.enter(b);
        let (cur, spec, rules, reader, lenient) = {
            let g = self.lock();
            (
                Arc::clone(&g.cur),
                g.files.get(&(level, tag.to_string())).cloned(),
                g.rules.get(&level).cloned().unwrap_or_default(),
                g.readers.get(&level).cloned(),
                g.lenient,
            )
        };
        if !cur.defs.contains_key(key) {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        }
        let Some(spec) = spec else {
            return Ok(false);
        };
        let old = read_text(b, reader.as_ref(), &spec.path)?;
        let Some(text) = file::remove(&old, key)? else {
            return Ok(false);
        };
        replace(b, level, &spec.path, &text)?;
        let parsed = file::read(
            b,
            file::Input {
                defs: &cur.defs,
                level,
                path: &spec.path,
                text: &text,
                rules: &rules,
                root: spec.root.as_deref(),
                lenient,
            },
        )
        .map_err(|p| {
            villa::Error::invalid(format!("The file was written but reads back wrong: {p}"))
        })?;
        let mut g = self.lock();
        let mut next = (*g.cur).clone();
        next.note_unread(
            level,
            tag,
            Unread::Keys {
                keys: parsed.bad,
                lines: parsed.lines,
                path: Some(spec.path.display().to_string()),
            },
        );
        next.entries
            .retain(|(_, l, t), _| !(*l == level && t == tag));
        for (k, e) in parsed.entries {
            next.entries.insert((k, level, tag.to_string()), e);
        }
        next.generation += 1;
        let generation = next.generation;
        g.cur = Arc::new(next);
        Self::announce(&mut g, vec![key.to_string()], generation);
        Ok(true)
    }

    /// Set KEY at a level that takes an id, for the project, stream, language, document or pane named SCOPE_ID. A
    /// project level with a file is written to it.
    pub fn set_scoped(
        &self,
        b: &saman::Blocking,
        key: &str,
        value: Value,
        level: Level,
        scope_id: &str,
    ) -> villa::Result<()> {
        if !level.takes_id() || level == Level::Override {
            return Err(villa::Error::invalid(format!(
                "The {level} level takes no scope id here."
            )));
        }
        check_id(scope_id)?;
        self.set_at(b, key, value, level, scope_id, Source::Runtime)
    }

    /// Remove what [`Settings::set_scoped`] put for KEY at the stream, language, document or pane level LEVEL, for the id
    /// SCOPE_ID: the value then falls back to the levels below it. The owner of a scope calls it when a newer version of
    /// its data no longer lists the key. A value that an extension set stays (it is the extension's to clear), and a key
    /// with no such value is left as it is: nothing changes, and no watcher is told. Watchers hear of a removed key. A
    /// file level or an override is refused.
    pub fn clear_scoped(&self, key: &str, level: Level, scope_id: &str) -> villa::Result<()> {
        if !level.is_scoped() {
            return Err(villa::Error::invalid(format!(
                "The {level} level holds no scoped values to clear."
            )));
        }
        check_id(scope_id)?;
        let at = (key.to_string(), level, scope_id.to_string());
        let mut g = self.lock();
        if g.cur
            .entries
            .get(&at)
            .is_none_or(|e| e.source != Source::Runtime)
        {
            return Ok(());
        }
        let mut next = (*g.cur).clone();
        next.entries.remove(&at);
        next.generation += 1;
        let generation = next.generation;
        g.cur = Arc::new(next);
        Self::announce(&mut g, vec![key.to_string()], generation);
        Ok(())
    }

    /// The keys that [`Settings::set_scoped`] put at the stream, language, document or pane level LEVEL for the id
    /// SCOPE_ID, sorted. An extension's value is not listed (it is the extension's to clear). The owner of a scope uses it
    /// with [`Settings::clear_scoped`] to drop the keys that a newer version of its data no longer lists. A file level
    /// or an override is refused.
    pub fn scoped_keys(&self, level: Level, scope_id: &str) -> villa::Result<Vec<String>> {
        if !level.is_scoped() {
            return Err(villa::Error::invalid(format!(
                "The {level} level holds no scoped values to list."
            )));
        }
        check_id(scope_id)?;
        let g = self.lock();
        Ok(g.cur
            .entries
            .iter()
            .filter(|((_, l, t), e)| *l == level && t == scope_id && e.source == Source::Runtime)
            .map(|((k, _, _), _)| k.clone())
            .collect())
    }

    /// An override of KEY for the project PROJECT, or for every project (None). It is in memory; ORIGIN says who
    /// asked (shown as `override (editor: ORIGIN)`).
    pub fn set_override(
        &self,
        b: &saman::Blocking,
        key: &str,
        value: Value,
        project: Option<&str>,
        origin: &str,
    ) -> villa::Result<()> {
        if let Some(p) = project {
            check_id(p)?;
        }
        self.set_at(
            b,
            key,
            value,
            Level::Override,
            project.unwrap_or(GLOBAL),
            Source::Override {
                source: origin.to_string(),
            },
        )
    }

    /// Drop the override of KEY for every project: a later value of the files wins again. Watchers hear of it.
    pub fn clear_override(&self, key: &str) {
        let at = (key.to_string(), Level::Override, GLOBAL.to_string());
        let mut g = self.lock();
        if !g.cur.entries.contains_key(&at) {
            return;
        }
        let mut next = (*g.cur).clone();
        next.entries.remove(&at);
        next.generation += 1;
        let generation = next.generation;
        g.cur = Arc::new(next);
        Self::announce(&mut g, vec![key.to_string()], generation);
    }

    /// Drop every override of the project PROJECT, or the ones for every project (None): the owner then sets the whole
    /// set again. Watchers hear of each key that had one.
    pub fn clear_overrides(&self, project: Option<&str>) {
        let tag = project.unwrap_or(GLOBAL);
        let mut g = self.lock();
        let keys: Vec<String> = g
            .cur
            .entries
            .keys()
            .filter(|(_, l, t)| *l == Level::Override && t == tag)
            .map(|(k, _, _)| k.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        let mut next = (*g.cur).clone();
        next.entries
            .retain(|(_, l, t), _| !(*l == Level::Override && t == tag));
        next.generation += 1;
        let generation = next.generation;
        g.cur = Arc::new(next);
        Self::announce(&mut g, keys, generation);
    }

    /// An extension's override of KEY at a scoped LEVEL, for the stream, language, document or pane named SCOPE_ID (in
    /// memory; its provenance names the extension). An extension never sets a level the user's files hold, nor the
    /// built-in one: that is refused.
    pub fn set_by_extension(
        &self,
        b: &saman::Blocking,
        extension: &str,
        key: &str,
        value: Value,
        level: Level,
        scope_id: &str,
    ) -> villa::Result<()> {
        if !level.is_scoped() {
            return Err(villa::Error::refused(
                "An extension does not set the user's levels or the built-in one.",
            ));
        }
        if scope_id.is_empty() {
            return Err(villa::Error::invalid("The scope id is empty."));
        }
        self.set_at(
            b,
            key,
            value,
            level,
            scope_id,
            Source::Extension(extension.to_string()),
        )
    }

    fn set_at(
        &self,
        b: &saman::Blocking,
        key: &str,
        value: Value,
        level: Level,
        tag: &str,
        source: Source,
    ) -> villa::Result<()> {
        if level == Level::BuiltIn {
            return Err(villa::Error::refused("Built-in settings are fixed."));
        }
        if level == Level::Setup {
            return Err(villa::Error::refused(
                "A setup's settings come from its file, not from a set.",
            ));
        }
        // the whole set is one turn: no other set or reload reads or writes the file between its read and its commit
        let _turn = self.turn.enter(b);
        // a short copy of what the set needs; the lock ends before the first step that blocks
        let (cur, spec, rules, reader, lenient) = {
            let g = self.lock();
            let spec = if level.is_file() {
                g.files.get(&(level, tag.to_string())).cloned()
            } else {
                None
            };
            (
                Arc::clone(&g.cur),
                spec,
                g.rules.get(&level).cloned().unwrap_or_default(),
                g.readers.get(&level).cloned(),
                g.lenient,
            )
        };
        let Some(def) = cur.defs.get(key) else {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        };
        let Some(value) = def.fit(&value) else {
            return Err(villa::Error::invalid(format!(
                "The value does not fit the setting `{key}`."
            )));
        };
        def.decode(&value)?;
        if file::denied(&rules, key) {
            return Err(villa::Error::refused(format!(
                "The setting `{key}` may not be set at the {level} level."
            )));
        }
        let root = spec.as_ref().and_then(|s| s.root.as_deref());
        if file::escapes(b, &rules, key, &value, root) {
            return Err(villa::Error::refused(format!(
                "The setting `{key}` names a path outside the project: it may not be set at the {level} level."
            )));
        }
        let fresh = match &spec {
            Some(spec) => {
                // a file level is written first: a failed write leaves memory as it was
                let text = file::edit(&read_text(b, reader.as_ref(), &spec.path)?, key, &value)?;
                replace(b, level, &spec.path, &text)?;
                let parsed = file::read(
                    b,
                    file::Input {
                        defs: &cur.defs,
                        level,
                        path: &spec.path,
                        text: &text,
                        rules: &rules,
                        root: spec.root.as_deref(),
                        lenient,
                    },
                )
                .map_err(|p| {
                    villa::Error::invalid(format!("The file was written but reads back wrong: {p}"))
                })?;
                Some((parsed.entries, parsed.bad, parsed.lines, &spec.path))
            }
            None => None,
        };
        // the commit, in one short lock, onto the settings as they are now (a define or a clear since the copy stays)
        let mut g = self.lock();
        let mut next = (*g.cur).clone();
        if let Some((entries, bad, lines, path)) = fresh {
            let path = Some(path.display().to_string());
            next.note_unread(
                level,
                tag,
                Unread::Keys {
                    keys: bad,
                    lines,
                    path,
                },
            );
            next.entries
                .retain(|(_, l, t), _| !(*l == level && t == tag));
            for (k, e) in entries {
                next.entries.insert((k, level, tag.to_string()), e);
            }
        } else {
            next.entries.insert(
                (key.to_string(), level, tag.to_string()),
                Entry {
                    value,
                    source,
                    remove: Vec::new(),
                },
            );
        }
        next.generation += 1;
        let generation = next.generation;
        g.cur = Arc::new(next);
        Self::announce(&mut g, vec![key.to_string()], generation);
        Ok(())
    }

    /// Read every attached file again (a missing file is an empty level). A file that cannot be read keeps its level as
    /// it was and is reported; so is each entry that could not be read, and each entry a restriction skipped. Watchers
    /// hear of every key that changed, for the global stack and for each project.
    pub fn reload(&self, b: &saman::Blocking) -> villa::Result<Vec<String>> {
        self.reload_all(b).map(|r| r.problems)
    }

    /// [`Settings::reload`], with the files that could not be given now.
    pub fn reload_all(&self, b: &saman::Blocking) -> villa::Result<Reloaded> {
        // the whole reload is one turn: no set writes a file between this read and the commit
        let _turn = self.turn.enter(b);
        // a short copy of what the reads need; the lock ends before the first read
        let (cur, files, readers, rules, lenient) = {
            let g = self.lock();
            (
                Arc::clone(&g.cur),
                g.files.clone(),
                g.readers.clone(),
                g.rules.clone(),
                g.lenient,
            )
        };
        let mut problems = Vec::new();
        let mut waits = Vec::new();
        let mut read = Vec::new();
        let mut refused = Vec::new();
        for ((level, tag), spec) in files {
            let text = match read_text(b, readers.get(&level), &spec.path) {
                Ok(t) => t,
                Err(e) if e.kind() == villa::Kind::Unavailable => {
                    waits.push(spec.path);
                    continue;
                }
                Err(e) => {
                    let problem = format!("{}: {e}", spec.path.display());
                    problems.push(problem.clone());
                    refused.push((level, tag, problem, spec.path.display().to_string()));
                    continue;
                }
            };
            let parsed = match file::read(
                b,
                file::Input {
                    defs: &cur.defs,
                    level,
                    path: &spec.path,
                    text: &text,
                    rules: rules.get(&level).map(Vec::as_slice).unwrap_or_default(),
                    root: spec.root.as_deref(),
                    lenient,
                },
            ) {
                Ok(p) => p,
                Err(problem) => {
                    problems.push(problem.clone());
                    refused.push((level, tag, problem, spec.path.display().to_string()));
                    continue;
                }
            };
            problems.extend(parsed.problems);
            let path = spec.path.display().to_string();
            read.push((level, tag, parsed.entries, parsed.bad, parsed.lines, path));
        }
        // the commit, in one short lock, onto the settings as they are now
        let mut g = self.lock();
        let mut next = (*g.cur).clone();
        for (level, tag, why, path) in refused {
            let path = Some(path);
            next.note_unread(level, &tag, Unread::File { why, path });
        }
        for (level, tag, entries, bad, lines, path) in read {
            let note = Unread::Keys {
                keys: bad.clone(),
                lines,
                path: Some(path),
            };
            next.note_unread(level, &tag, note);
            let mut fresh: BTreeMap<(String, Level, String), Entry> = entries
                .into_iter()
                .map(|(k, e)| ((k, level, tag.clone()), e))
                .collect();
            for key in bad.into_keys() {
                let id = (key.clone(), level, tag.clone());
                if next
                    .defs
                    .get(&key)
                    .is_some_and(|d| d.on_error == OnError::LastGood)
                    && let Some(old) = g.cur.entries.get(&id)
                {
                    fresh.entry(id).or_insert_with(|| old.clone());
                }
            }
            next.entries
                .retain(|(_, l, t), _| !(*l == level && *t == tag));
            next.entries.extend(fresh);
        }
        let projects: BTreeSet<&str> = [&*g.cur, &next]
            .into_iter()
            .flat_map(|s| s.entries.keys())
            .filter(|(_, l, t)| l.is_project() && t != GLOBAL)
            .map(|(_, _, t)| t.as_str())
            .collect();
        let mut scopes = vec![Scope::default()];
        scopes.extend(projects.into_iter().map(|p| Scope {
            project: Some(p.to_string()),
            ..Scope::default()
        }));
        let mut changed: Vec<String> = Vec::new();
        for key in next.defs.keys() {
            let differs = scopes.iter().any(|scope| {
                let was = g.cur.resolve(key, scope).ok();
                let now = next.resolve(key, scope).ok();
                was != now
            });
            if differs {
                changed.push(key.clone());
            }
        }
        if !changed.is_empty() {
            next.generation += 1;
            let generation = next.generation;
            g.cur = Arc::new(next);
            Self::announce(&mut g, changed, generation);
        } else if next.unread != g.cur.unread {
            // no value moved, but whether the files say the same did: no new generation, and nobody is told
            g.cur = Arc::new(next);
        }
        Ok(Reloaded { problems, waits })
    }
}

/// A project id or scope id: not empty, and not the global tag.
fn check_id(id: &str) -> villa::Result<()> {
    if id.is_empty() || id == GLOBAL {
        return Err(villa::Error::invalid("The id is empty or reserved."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;

    use super::{Kind, Level, Settings};

    /// The bound of a wait for a message that a failed set would never send: the test fails in seconds.
    const BOUND: Duration = Duration::from_secs(10);

    /// Catches: a set that does not hold its turn for its whole file step (the turn taken late, ended early or
    /// removed): the turn is free while the first set is inside its file read. The end checks catch a set that loses
    /// the other set's key in memory or on disk.
    #[test]
    fn two_sets_of_different_keys_take_turns_and_both_survive() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let path = sb.home().join("user.toml");
            eitri::replace_file(b, &path, b"").expect("the file is written");
            let s = Arc::new(Settings::new());
            s.define("editor.tab-width", Kind::Int, json!(8))
                .expect("defines");
            s.define("editor.theme", Kind::Str, json!("light"))
                .expect("defines");
            s.attach(Level::User, &path).expect("attaches");
            // each read of the user file says so, then waits at its own gate: the first set stops in its file step
            let (in_step_tx, in_step) = mpsc::channel::<()>();
            let (first_go, first_gate) = mpsc::channel::<()>();
            let (later_go, later_gate) = mpsc::channel::<()>();
            later_go.send(()).expect("the later gate opens");
            let gates = Arc::new(Mutex::new(VecDeque::from([first_gate, later_gate])));
            s.read_files_with(
                Level::User,
                Arc::new(move |b, p| {
                    let gate = saman::lock(&gates).pop_front().expect("two reads only");
                    in_step_tx.send(()).expect("the test listens");
                    saman::recv(b, &gate).expect("the test opens the gate");
                    eitri::read_string(b, p, 1 << 20)
                        .map(|t| Some(t.into_bytes()))
                        .map_err(|e| villa::Error::invalid(e.to_string()))
                }),
            );
            let s1 = Arc::clone(&s);
            let first = saman::spawn_thread("skipan-set-first", move |b| {
                s1.set(b, "editor.tab-width", json!(3), Level::User)
            })
            .expect("a thread");
            saman::recv_timeout(b, &in_step, BOUND).expect("the first set reads the file");
            assert!(
                s.turn.try_enter().is_none(),
                "the turn is free while the first set is in its file step"
            );
            first_go.send(()).expect("the first gate opens");
            saman::join(b, first)
                .expect("no panic")
                .expect("the first set");
            assert!(
                s.turn.try_enter().is_some(),
                "the turn is free after the set"
            );

            // the later set runs after the first ended: both keys are in memory and in the file
            s.set(b, "editor.theme", json!("dark"), Level::User)
                .expect("the later set");
            assert_eq!(s.get::<i64>("editor.tab-width").expect("get"), 3);
            assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
            let again = Settings::new();
            again
                .define("editor.tab-width", Kind::Int, json!(8))
                .expect("defines");
            again
                .define("editor.theme", Kind::Str, json!("light"))
                .expect("defines");
            again.attach(Level::User, &path).expect("attaches");
            assert_eq!(again.reload(b).expect("reloads"), Vec::<String>::new());
            assert_eq!(again.get::<i64>("editor.tab-width").expect("get"), 3);
            assert_eq!(again.get::<String>("editor.theme").expect("get"), "dark");
        })
        .unwrap();
    }
}
