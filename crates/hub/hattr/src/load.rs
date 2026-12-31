//! Reading the settings files (design §11.1, §5.2): the stack of levels through `skipan`, the file checks, and the
//! fallbacks.
//!
//! - The levels the hub reads are the shipped defaults (`built-in`), `<config>/settings.toml` (`user`),
//!   `<config>/machine.toml` (`machine`), and per served project its `.drgnx/settings.toml` (`project`) and its
//!   project-local file under `<config>/projects/<id>/` (`project-local`).
//! - A user, machine or project-local file is checked on open: a link is followed (a stow link); what it points at
//!   must be a regular file of at most 1 MiB, owned by the user, writable by nobody else.  A project's file is in the
//!   repository: it gets the size and depth limits only.
//! - A file that a program is writing now ([`Writing`]): nothing of it is taken, and it is no problem. The close wakes the
//!   reader again.
//! - A file that does not read (refused, or not well-formed): its level stays as it was, so every `strict` setting has
//!   its shipped default and every other one its last good value from `kv` (else its default).  One problem says why.
//! - An entry whose value does not fit falls back alone, by the same rule; its problem names the file and the line.
//! - A writing style name that names no style (the shipped ones, the user's `styles` folder) is a problem of its file
//!   at its line; the name stays, and the session that starts with it is refused.
//! - Every other key is skipped (the editor's, a package's, an unknown name): never an error.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runstav::methods::gateway::ProviderConfig;
use serde_json::Value;
use skipan::{Kind, Level, Options, Scope, SettingsSnapshot};

use super::writing::Writing;
use super::{OnError, RUNTIME, RuntimeValues, STYLE_KEY, defaults, overrides, providers};

/// The user's file, in the config folder.
pub const FILE: &str = skipan::USER_FILE;

/// The machine's file, in the config folder.
pub const MACHINE_FILE: &str = skipan::MACHINE_FILE;
/// A repository's shared settings file, under the worktree.
pub const PROJECT_FILE: &str = skipan::PROJECT_FILE;
/// The folder of the project-local files in the config folder: `projects/<id>/settings.toml`.
pub const PROJECTS_DIR: &str = "projects";

/// The `kv` key of the last good values: a JSON object, setting → the JSON text of its value.
pub const KV_LAST_GOOD: &str = "settings-last-good";

/// The largest settings file read (the config layer's limit).
pub const MAX_BYTES: u64 = 1 << 20;

/// The last good values of the `LastGood` settings, as `runtime.db` keeps them: setting → the JSON text of the value
/// that last decoded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kv {
    pub last_good: BTreeMap<String, String>,
}

impl Kv {
    /// The kept JSON TEXT (none, or one that does not read: no last good value).
    pub fn from_text(text: Option<&str>) -> Kv {
        Kv {
            last_good: text
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_default(),
        }
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string(&self.last_good).expect("a map of strings serializes")
    }
}

/// How the user's file read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    /// There is none: every setting has its default.
    Absent,
    Ok,
    /// Refused, or not well-formed: the fallbacks hold for every runtime setting.
    Failed,
}

/// Something the user should hear about (one `notice` each): a file, or one runtime setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The setting it is about; none for a file.
    pub setting: Option<&'static str>,
    /// The line in the file, when it is at one.
    pub line: Option<u32>,
    pub text: String,
}

/// One read: the values, the provider table they give, the problems, and the last good values to keep.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub file: FileState,
    pub values: RuntimeValues,
    /// The provider table: the presets with the user's providers over them by id ([`providers::table`]).
    pub providers: Vec<ProviderConfig>,
    pub problems: Vec<Problem>,
    /// What `kv` keeps after this read.
    pub kv: Kv,
}

/// What a file looked like when it was read: a change of any part reads it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamp {
    Absent,
    /// It could not be looked at (its problem stands until it can).
    Unreadable,
    File {
        dev: u64,
        ino: u64,
        len: u64,
        mtime: i64,
        mtime_nsec: i64,
        mode: u32,
        uid: u32,
    },
}

/// The stamps of the settings files, by path.
pub(crate) type Stamps = BTreeMap<PathBuf, Stamp>;

/// The stamps of FILES now.
pub(crate) fn stamps(b: &saman::Blocking, files: Vec<PathBuf>) -> Stamps {
    files
        .into_iter()
        .map(|p| {
            let s = stamp(b, &p);
            (p, s)
        })
        .collect()
}

/// PATH's stamp, through a link.
pub fn stamp(b: &saman::Blocking, path: &Path) -> Stamp {
    match eitri::fs::metadata(b, path) {
        Ok(m) => Stamp::File {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            mode: m.mode(),
            uid: m.uid(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stamp::Absent,
        Err(_) => Stamp::Unreadable,
    }
}

/// PATH's bytes, or none when there is no file, or why it is refused.  The checks are made on the file opened (a
/// link followed), so what is checked is what is read; a FIFO or device is opened without waiting and refused.
pub fn read_checked(b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
    let file = match eitri::open_following(b, path) {
        Ok(f) => f,
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(villa::Error::io(format!("cannot be opened: {e}"))),
    };
    let meta = file
        .metadata()
        .map_err(|e| villa::Error::io(format!("cannot be looked at: {e}")))?;
    if !meta.is_file() {
        return Err(villa::Error::invalid("is not a regular file"));
    }
    if meta.len() > MAX_BYTES {
        return Err(villa::Error::invalid(format!(
            "is over 1 MiB ({} bytes)",
            meta.len()
        )));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(villa::Error::invalid(format!(
            "is owned by user {}, not by you",
            meta.uid()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(villa::Error::invalid(format!(
            "is writable by others (mode {:o}): chmod go-w it",
            meta.mode() & 0o777
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| villa::Error::invalid(format!("cannot be read: {e}")))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(villa::Error::invalid("is over 1 MiB"));
    }
    Ok(Some(bytes))
}

/// The key's definition for the stack: a value of any shape, checked by the one decoder (`overrides::from_json`).
fn decoder(name: &'static str) -> skipan::Decoder {
    Arc::new(move |v| {
        overrides::from_json(name, v, &mut RuntimeValues::default()).map_err(|r| {
            if r.path.is_empty() {
                villa::Error::invalid(r.message)
            } else {
                villa::Error::invalid(format!("{}: {}", r.path, r.message))
            }
        })
    })
}

/// A stack with every runtime setting defined, the last good values of KV seeded at the user level, and the checks
/// of the files in place.  No file is attached yet.  A file that WRITING says is being written is not read.
pub(crate) fn build_stack(kv: &Kv, writing: &Arc<Writing>) -> skipan::Settings {
    let stack = skipan::Settings::new();
    stack.skip_unknown_keys();
    let d = defaults();
    for s in RUNTIME {
        let default = d.json.get(s.name).cloned().unwrap_or(Value::Null);
        stack
            .define_with(
                s.name,
                Kind::Value,
                default,
                Options {
                    merge: s.merge,
                    on_error: match s.on_error {
                        OnError::Strict => skipan::OnError::Strict,
                        OnError::LastGood => skipan::OnError::LastGood,
                    },
                    decoder: Some(decoder(s.name)),
                },
            )
            .expect("a runtime setting defines");
    }
    // the disk engine's settings (`disk.*`): one key each, read by the resolver of the hub's disk policy
    crate::disk::define(&stack);
    // the editor's settings (`ui.zoom`, `font.*`): the shipped file's `[[setting]]` tables, the one data the editor
    // defines its own copy from. The hub is their one writer (`settings/set`); it reads none of them itself.
    skipan::define_shipped(&stack, super::DEFAULTS).expect("the shipped editor settings define");
    // what each of the hub's own keys says to the settings page (the disk keys give theirs where they are defined)
    crate::facts::set_all(&stack);
    stack
        .restrict(Level::Project, crate::trust::rules())
        .expect("the project level takes rules");
    let whole = |read: fn(&saman::Blocking, &Path) -> villa::Result<Option<Vec<u8>>>| {
        let writing = writing.clone();
        let reader: skipan::FileReader =
            Arc::new(move |b, path| writing.whole(path, || read(b, path)));
        reader
    };
    for level in [Level::User, Level::Machine, Level::ProjectLocal] {
        stack.read_files_with(level, whole(read_checked));
    }
    stack.read_files_with(Level::Project, whole(skipan::read_file));
    for (name, text) in &kv.last_good {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            // a name that is no longer a setting, or a value that no longer fits, is simply not kept
            annall::done(
                stack.seed(name, v, Level::User, ""),
                "seeding a last good value",
            );
        }
    }
    stack
}

/// The user's and the machine's file of CONFIG_DIR, attached to STACK.
pub(crate) fn attach_config(stack: &skipan::Settings, config_dir: &Path) {
    for (level, file) in [(Level::User, FILE), (Level::Machine, MACHINE_FILE)] {
        stack
            .attach(level, config_dir.join(file))
            .expect("the user and machine levels take a file");
    }
}

/// The settings files in CONFIG_DIR with KV's last good values for the fallbacks (no file: the defaults).
pub fn load(b: &saman::Blocking, config_dir: &Path, kv: &Kv) -> Loaded {
    let writing = Arc::new(Writing::default());
    let stack = build_stack(kv, &writing);
    attach_config(&stack, config_dir);
    let user = config_dir.join(FILE);
    let (read, _) = reload(b, &stack, Some(&user), &LastRead::default(), &writing);
    assemble(&stack, &read)
}

/// What one read of the files found: skipan's problems (and the style problem), and how the user's file read.  It is
/// made only where the files are read ([`reload`]); the values are assembled from it without a read of their own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LastRead {
    pub problems: Vec<String>,
    pub file: FileState,
}

impl Default for LastRead {
    fn default() -> Self {
        LastRead {
            problems: Vec::new(),
            file: FileState::Absent,
        }
    }
}

/// STACK's files read again, and USER_FILE's state (none: a front with no config folder): skipan's problems, then the
/// style problem ([`style_problem`]). A file that is being written now is not taken: what the read BEFORE found of it
/// stays, and it is in the second value.
pub(crate) fn reload(
    b: &saman::Blocking,
    stack: &skipan::Settings,
    user_file: Option<&Path>,
    before: &LastRead,
    writing: &Writing,
) -> (LastRead, Vec<PathBuf>) {
    let (problems, waits) = match stack.reload_all(b) {
        Ok(skipan::Reloaded {
            mut problems,
            waits,
        }) => {
            problems.extend(style_problem(b, stack));
            for w in &waits {
                let of = format!("{}:", w.display());
                for p in before.problems.iter().filter(|p| p.starts_with(&of)) {
                    if !problems.contains(p) {
                        problems.push(p.clone());
                    }
                }
            }
            (problems, waits)
        }
        Err(e) => (vec![format!("the settings did not reload: {e}")], vec![]),
    };
    let file = match user_file {
        None => FileState::Absent,
        Some(p) if waits.iter().any(|w| w == p) => before.file,
        // a save that begins only now: its event wakes the reader again
        Some(p) => file_state(b, p, writing).unwrap_or(before.file),
    };
    (LastRead { problems, file }, waits)
}

/// The problem of the writing style a settings file names, when no style has that name (decoding takes any name, so
/// the styles folder is checked here, at the load of the file).  A name from no file (the default, an override) is
/// not this check's: an override is checked when it is sent.
pub(crate) fn style_problem(b: &saman::Blocking, stack: &skipan::Settings) -> Option<String> {
    let snap = stack.snapshot();
    let scope = Scope::default();
    let Ok(skipan::Provenance {
        source: skipan::Source::File { path, line },
        ..
    }) = snap.provenance(STYLE_KEY)
    else {
        return None;
    };
    let name = snap.value_in(STYLE_KEY, &scope).ok()?;
    let e = super::check_style(b, name.as_str().unwrap_or_default()).err()?;
    Some(format!(
        "{}:{line}: `{STYLE_KEY}`: {}",
        path.display(),
        e.message()
    ))
}

/// The user's file at PATH, as the last read found it; none while it is being written.
fn file_state(b: &saman::Blocking, path: &Path, writing: &Writing) -> Option<FileState> {
    let state = match writing.whole(path, || read_checked(b, path)) {
        Ok(None) => FileState::Absent,
        Err(e) if e.kind() == villa::Kind::Unavailable => return None,
        Err(_) => FileState::Failed,
        Ok(Some(bytes)) => match std::str::from_utf8(&bytes)
            .ok()
            .and_then(|t| skipan::parse_toml(t).ok())
        {
            Some(_) => FileState::Ok,
            None => FileState::Failed,
        },
    };
    Some(state)
}

/// STACK's global values with what the last READ found (skipan's messages, the user's file).  Nothing is read here.
pub(crate) fn assemble(stack: &skipan::Settings, read: &LastRead) -> Loaded {
    let snap = stack.snapshot();
    let values = values_in(&snap, &Scope::default());
    let d = defaults();
    let (providers, skipped) = providers::table(&d.presets, &values.ai_providers);
    let mut problems: Vec<Problem> = read.problems.iter().map(|t| problem(t)).collect();
    problems.extend(skipped_problems(skipped));
    problems.extend(old_keys(&snap, &values));
    let mut kept = Kv::default();
    for s in RUNTIME.iter().filter(|s| s.on_error == OnError::LastGood) {
        if snap
            .provenance(s.name)
            .is_ok_and(|p| p.level == Level::User)
            && let Ok(v) = snap.value_in(s.name, &Scope::default())
        {
            kept.last_good.insert(s.name.to_string(), v.to_string());
        }
    }
    Loaded {
        file: read.file,
        values,
        providers,
        problems,
        kv: kept,
    }
}

/// One problem for each key that an earlier version had and that does nothing now, where SNAP's files or VALUES have it.
fn old_keys(snap: &SettingsSnapshot, values: &RuntimeValues) -> Vec<Problem> {
    let mut out = vec![];
    if let Some(key) = overrides::old_sizing_key(&values.jobs_sizing) {
        out.push(old_key(snap, "jobs.sizing", &format!("jobs.sizing.{key}")));
    }
    let folders = crate::disk::OLD_MAX_FOLDERS;
    if snap
        .provenance(folders)
        .is_ok_and(|p| p.level != Level::BuiltIn)
    {
        out.push(old_key(snap, folders, folders));
    }
    out
}

/// The problem of the old key KEY, which the value of SETTING holds.
fn old_key(snap: &SettingsSnapshot, setting: &str, key: &str) -> Problem {
    let source = snap.provenance(setting).ok().map(|p| p.source);
    let (at, line) = match source {
        Some(skipan::Source::File { path, line }) => {
            (format!("{}:{line}: ", path.display()), Some(line))
        }
        _ => (String::new(), None),
    };
    Problem {
        setting: RUNTIME.iter().map(|s| s.name).find(|n| *n == setting),
        line,
        text: format!(
            "{at}`{key}` is an old key that does nothing now (the runners keep the results of builds): remove it; the next \
             version does not know it"
        ),
    }
}

/// SNAP's runtime values for SCOPE: each setting's value in effect, decoded.  A value that does not decode (only a
/// seeded one can not) leaves the shipped default.
pub(crate) fn values_in(snap: &SettingsSnapshot, scope: &Scope) -> RuntimeValues {
    let mut values = defaults().values.clone();
    for s in RUNTIME {
        if let Ok(v) = snap.value_in(s.name, scope)
            && let Err(e) = overrides::from_json(s.name, &v, &mut values)
        {
            tracing::warn!("the value of {} is not used: {}", s.name, e.message);
        }
    }
    // a user who set only `search.battery-gpu = "pause"` holds every local source on battery: the shipped `battery-engine`
    // does not start the built-in model there. A `battery-engine` that is set is taken as it is
    let shipped = snap
        .provenance_in("search.battery-engine", scope)
        .is_ok_and(|p| p.level == Level::BuiltIn);
    if shipped && values.search_battery_gpu.as_deref().map(str::trim) == Some("pause") {
        values.search_battery_engine = false;
    }
    values
}

/// A problem skipan reported (`PATH:LINE: message`, or `PATH: message`) as the hub's: the setting it names in
/// backticks, the line, and what the fallback was.
fn problem(text: &str) -> Problem {
    let setting = RUNTIME
        .iter()
        .find(|s| text.contains(&format!("`{}`", s.name)));
    let line = text.find(".toml:").and_then(|i| {
        text[i + ".toml:".len()..]
            .split(':')
            .next()
            .and_then(|n| n.parse().ok())
    });
    let falls_back = ["does not fit", "was refused", "not usable"]
        .iter()
        .any(|m| text.contains(m));
    let text = match (setting, falls_back) {
        (Some(s), true) if s.on_error == OnError::Strict => {
            format!("{text}; it uses the shipped default")
        }
        (Some(_), true) => format!("{text}; it keeps its last good value, else its default"),
        _ => text.to_string(),
    };
    Problem {
        setting: setting.map(|s| s.name),
        line,
        text,
    }
}

/// The problems of the providers [`providers::table`] left out (SKIPPED: each with why).
pub(crate) fn skipped_problems(skipped: Vec<String>) -> impl Iterator<Item = Problem> {
    skipped.into_iter().map(|text| Problem {
        setting: Some("ai.providers"),
        line: None,
        text: format!("ai.providers: {text}; that provider is left out"),
    })
}
