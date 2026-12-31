//! The hub's settings in use: the `skipan` stack with its files, the editor's overrides on top, and what the hub
//! reads from it ([`Current`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use runstav::methods::hub::{SettingsFileState, SettingsStatus};
use serde::Serialize;
use serde_json::{Value, json};
use skipan::Scope;

use super::load::{self, FileState, Kv, Loaded, Problem};
use super::overrides::{self, Override};
use super::writing::Writing;
use super::{RuntimeValues, defaults, providers, trust};

mod list;
mod view;
pub use view::View;

/// A setting as one level's file has it.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerValue {
    /// `project-local`, `project`, `machine`, `user` or `default`.
    pub level: &'static str,
    pub value: Value,
    /// The file (none for the shipped default).
    pub file: Option<PathBuf>,
}

/// A setting's value in effect, where it comes from, and every level that sets it, the winner first.
#[derive(Clone, Debug, PartialEq)]
pub struct Explained {
    pub value: Value,
    pub from: String,
    pub layers: Vec<LayerValue>,
}

/// The last read of the settings files.
#[derive(Debug)]
pub struct Current {
    pub loaded: Loaded,
    /// The editor's settings (the shipped `[[setting]]` tables) as they are for no project: the hub reads none of them
    /// itself, but a change of one is a change of `settings` on the bus, which the editor follows.
    pub editor: Vec<(String, Value)>,
}

/// The values of the settings that are not runtime settings (the editor's), key by key, for no project.
fn editor_values(stack: &skipan::Settings) -> Vec<(String, Value)> {
    let snap = stack.snapshot();
    snap.keys()
        .filter(|k| !super::RUNTIME.iter().any(|s| s.name == *k))
        .filter_map(|k| Some((k.to_owned(), snap.value_in(k, &Scope::default()).ok()?)))
        .collect()
}

impl Current {
    /// `status.settings`.
    pub fn status(&self) -> SettingsStatus {
        let l = &self.loaded;
        SettingsStatus {
            file: match l.file {
                FileState::Failed => SettingsFileState::Failed,
                FileState::Ok | FileState::Absent => SettingsFileState::Ok,
            },
            problems: l.problems.len() as u64,
            presets: l.providers.len() as u64,
            profiles: l.values.profile_names().len() as u64,
        }
    }

    /// Each problem as the `notice` event's data.
    pub fn notices(&self) -> Vec<Value> {
        self.loaded.problems.iter().map(notice).collect()
    }
}

/// PROBLEM as a `notice` (one id per setting, or for the file).
fn notice(problem: &Problem) -> Value {
    json!({
        "source": "hub",
        "level": "warning",
        "key": format!("settings-{}", problem.setting.unwrap_or("file")),
        "life": "event",
        "text": problem.text,
    })
}

/// How long a held override waits for the user's answer.
pub const PENDING_WAIT: Duration = Duration::from_secs(120);

/// An override of a trust key waiting for the user: what the card shows.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pending {
    pub id: String,
    pub key: String,
    /// The value in force now (none when the setting holds none), and where it comes from.
    pub old: Option<Value>,
    pub old_from: String,
    pub new: Value,
    /// Who asked: the override's `source` (the user, an extension, an agent session).
    pub origin: String,
    /// The project, or none for all projects.
    pub project: Option<String>,
}

/// What `config/settings` did: the overrides applied, and the ones held for the user.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub applied: u64,
    pub pending: Vec<Pending>,
}

/// What `config/settings-confirm` did, and the notices to send.
#[derive(Clone, Debug, PartialEq)]
pub struct Confirmed {
    pub applied: bool,
    pub notices: Vec<Value>,
}

struct Held {
    pending: Pending,
    /// When nobody answering stops mattering: [`PENDING_WAIT`] after it was held.
    deadline: stund::Deadline,
}

#[derive(Default)]
struct HeldSet {
    next: u64,
    list: Vec<Held>,
}

/// The refusal of PENDING's override as a `notice`.
fn refused_notice(p: &Pending, why: &str) -> Value {
    json!({
        "source": "hub",
        "level": "warning",
        "key": format!("settings-override-{}", p.key),
        "life": "event",
        "text": format!(
            "The override of `{}`{} was refused: {why}; nothing changed.",
            p.key,
            p.project.as_deref().map_or(String::new(), |x| format!(" for project {x}")),
        ),
    })
}

/// The checks `config/settings` makes of a whole set before anything changes.
fn check_set(project: Option<&str>, list: &[Override]) -> Result<(), runstav::wire::Error> {
    if project == Some("global") {
        return Err(runstav::wire::Error::new(
            runstav::wire::ErrorCode::InvalidParams,
            "global is the name of the global set, not a project",
        )
        .with_path("project"));
    }
    if let Err((i, why)) = overrides::validate(list, project.is_some()) {
        return Err(runstav::wire::Error::new(
            runstav::wire::ErrorCode::InvalidParams,
            why.message,
        )
        .with_path(format!("overrides[{i}].{}", why.path)));
    }
    Ok(())
}

/// The style names of LIST checked against the styles folder (on the FS class): the first one that names no style
/// is refused with its path, as [`check_set`] refuses a value.
async fn check_set_styles(list: &[Override]) -> Result<(), runstav::wire::Error> {
    let names: Vec<(usize, String)> = list
        .iter()
        .enumerate()
        .filter(|(_, o)| o.name == super::STYLE_KEY)
        .filter_map(|(i, o)| o.value.as_str().map(|s| (i, s.to_string())))
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let first_bad = saman::blocking::FS
        .run("hattr-style-check", move |b| {
            names.into_iter().find_map(|(i, name)| {
                super::check_style(b, &name)
                    .err()
                    .map(|e| (i, e.message().to_string()))
            })
        })
        .await
        .map_err(|e| stofn::errors::internal(format!("the styles were not checked: {e}")))?;
    match first_bad {
        None => Ok(()),
        Some((i, message)) => Err(runstav::wire::Error::new(
            runstav::wire::ErrorCode::InvalidParams,
            message,
        )
        .with_path(format!("overrides[{i}].value"))),
    }
}

/// A project the hub serves: the worktree its `project` file is read from, the main checkout (the id's path, and
/// the base of its project-local file's header) and where the project-local file is (none without a config folder).
#[derive(Clone, Debug)]
struct Served {
    worktree: PathBuf,
    main: PathBuf,
    local: Option<PathBuf>,
}

/// Which `.git` entry a folder is under: where it is, its file, when it was made, and for a `.git` file when it was last
/// changed (it can be written over to name another repository; a `.git` folder changes with each commit). A read of the
/// file system, no process.
type GitMark = (
    PathBuf,
    u64,
    u64,
    Option<std::time::SystemTime>,
    Option<(i64, i64)>,
);

/// The [`GitMark`] of the folder AT; none outside a repository.
fn git_mark(b: &saman::Blocking, at: &Path) -> Option<GitMark> {
    use std::os::unix::fs::MetadataExt as _;
    at.ancestors().find_map(|a| {
        let entry = a.join(".git");
        let meta = eitri::fs::symlink_metadata(b, &entry).ok()?;
        let changed = meta.is_file().then(|| (meta.ctime(), meta.ctime_nsec()));
        let made = meta.created().ok();
        Some((entry, meta.dev(), meta.ino(), made, changed))
    })
}

impl Served {
    /// The project file of the worktree.
    fn project_file(&self) -> PathBuf {
        self.worktree.join(load::PROJECT_FILE)
    }
}

/// The hub's settings: read at start, and again whenever a file's stamp changed when a session starts (and on
/// `config/changed`, unified settings Task 21).
pub struct Settings {
    /// Every runtime setting, defined, with the files attached by [`Settings::open`].
    stack: Arc<skipan::Settings>,
    /// What is in effect for no project: the files' values, the global overrides over them.
    current: Mutex<Arc<Current>>,
    /// What the last read of the files found (skipan's problems, the user's file): written only where the files are
    /// read ([`load::reload`]), so a recompute reads no file.
    last_read: Mutex<load::LastRead>,
    /// The stamps of the attached files as they were last taken.
    stamps: Mutex<load::Stamps>,
    /// The files that a program is writing now: nothing of them is taken ([`Settings::writing`]).
    writing: Arc<Writing>,
    /// The projects the hub serves, by project id ([`Settings::serve`]).
    served: Mutex<BTreeMap<String, Served>>,
    /// The project that identify gave for a folder, with the [`GitMark`] the folder had then.
    identified: Mutex<BTreeMap<PathBuf, (Option<GitMark>, String)>>,
    /// Told when a project is served ([`Settings::served_moved`]).
    served_moved: tokio::sync::Notify,
    /// The overrides of trust keys waiting for the user ([`Settings::ask_overrides`]); never stored.
    held: Mutex<HeldSet>,
    /// The `kv` row of the last good values, as it was written.
    kept: Mutex<Kv>,
    /// The editor's sets (`config/settings`).
    pub(crate) overrides: Mutex<overrides::Overrides>,
    overrides_loaded: AtomicBool,
    read_once: AtomicBool,
    /// One read, or one set of overrides, at a time: each runs as a job of this owner ([`Settings::refresh`],
    /// [`Settings::set_overrides`]).
    turns: Mutex<saman::ordered::Ordered>,
    /// The config folder and `runtime.db`, once the server opened it.
    store: OnceLock<(PathBuf, urdr::Handle)>,
    /// `decisions.db`, where the editor's sets are kept ([`Settings::keep_overrides`]); none in a test front that keeps
    /// them in memory only.
    decided: OnceLock<urdr::Handle>,
    /// The agent programs of the installed extensions, asked at each read ([`Settings::agents_of_extensions`]).
    extensions: OnceLock<ExtensionAgents>,
    /// Norn's door to the project table: the one definition of which project a folder is in
    /// ([`Settings::bind_projects`]). The levels are keyed by the id it mints; these settings keep no definition of their
    /// own.
    door: OnceLock<norn::project::Door>,
    /// The hub's change bus, once the hub made these settings the owner of `settings` on it
    /// ([`Settings::publish_to`]): the instance (made with the owner: the values are read from the files again at each
    /// start, so a restart is a new instance and every subscriber reads them again) and the version after each change.
    bus: OnceLock<(straumr::Bus, String)>,
    version: AtomicU64,
    /// Held across the replace of `current`, the step of `version` and the publish of that version, so that versions
    /// reach the bus in order and an older build of `current` never replaces a newer one.
    order: Mutex<()>,
    /// The generation of the stack at the last recompute, under `order`.
    published: AtomicU64,
    /// The generation of what a [`View`] is made of: every change of the settings goes through `recompute`, which
    /// moves it.
    view_moved: tokio::sync::watch::Sender<u64>,
}

/// What gives the profiles of the installed extensions' agent programs.
pub struct ExtensionAgents(Box<dyn Fn() -> Vec<super::AgentProfile> + Send + Sync>);

impl std::fmt::Debug for ExtensionAgents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExtensionAgents")
    }
}

/// The settings' name on the change bus.
pub const BUS_STORE: &str = "settings";

impl Default for Settings {
    fn default() -> Self {
        Settings::new()
    }
}

impl Drop for Settings {
    /// Only asks: the owner of the turns ends by itself, and nothing waits for it here.
    fn drop(&mut self) {
        self.stop_turns();
    }
}

impl Settings {
    /// The shipped defaults only, until [`Settings::open`] and [`Settings::refresh`].
    pub fn new() -> Settings {
        let d = defaults();
        let values = d.values.clone();
        let (providers, _) = providers::table(&d.presets, &values.ai_providers);
        let writing = Arc::new(Writing::default());
        let stack = Arc::new(load::build_stack(&Kv::default(), &writing));
        let initial = Arc::new(Current {
            loaded: Loaded {
                file: FileState::Absent,
                values,
                providers,
                problems: Vec::new(),
                kv: Kv::default(),
            },
            editor: editor_values(&stack),
        });
        Settings {
            published: AtomicU64::new(stack.snapshot().generation()),
            stack,
            current: Mutex::new(initial),
            last_read: Mutex::new(load::LastRead::default()),
            stamps: Mutex::new(load::Stamps::new()),
            writing,
            served: Mutex::new(BTreeMap::new()),
            identified: Mutex::new(BTreeMap::new()),
            served_moved: tokio::sync::Notify::new(),
            held: Mutex::new(HeldSet::default()),
            kept: Mutex::new(Kv::default()),
            overrides: Mutex::new(overrides::Overrides::default()),
            overrides_loaded: AtomicBool::new(false),
            read_once: AtomicBool::new(false),
            turns: Mutex::new(saman::ordered::Ordered::new("settings-turns")),
            store: OnceLock::new(),
            decided: OnceLock::new(),
            extensions: OnceLock::new(),
            door: OnceLock::new(),
            bus: OnceLock::new(),
            version: AtomicU64::new(0),
            order: Mutex::new(()),
            view_moved: tokio::sync::watch::channel(0).0,
        }
    }

    /// The owner of the turns ([`Settings::refresh`], [`Settings::set_overrides`]) started in TREE, on the runtime the caller
    /// runs in: the hub's start does it, after [`Settings::open`]. Until then a turn is refused. A running owner stays
    /// (false); one that has ended (its runtime ended, as a test's does between its runtimes) is replaced by a new one, by
    /// this call only: a turn between the end and this call is refused, never started by itself.
    pub fn start_turns(&self, tree: &saman::tree::Tree) -> bool {
        let mut turns = saman::lock(&self.turns);
        if turns.running() {
            return false;
        }
        *turns = saman::ordered::Ordered::new("settings-turns");
        turns.start(tree)
    }

    /// The owner of the turns asked to end: the job that runs finishes, the ones queued end. Only asks, never waits (the
    /// drop of the settings does it too).
    pub fn stop_turns(&self) {
        saman::lock(&self.turns).stop();
    }

    /// The owner of the turns now.
    fn turns(&self) -> saman::ordered::Ordered {
        saman::lock(&self.turns).clone()
    }

    /// DOOR is where the project of a folder is asked from (the hub binds it once, as it opens the store).
    pub fn bind_projects(&self, door: norn::project::Door) {
        if self.door.set(door).is_err() {
            tracing::warn!("the settings are bound to a project door already");
        }
    }

    /// The project of FOLDER by the door: its minted id and its main checkout. Blocking: runs git, and reads or writes
    /// the project table.
    fn identify(
        &self,
        b: &saman::Blocking,
        folder: &Path,
    ) -> std::io::Result<norn::project::Identity> {
        let door = self.door.get().ok_or_else(|| {
            std::io::Error::other("the settings have no project door: the hub binds one at start")
        })?;
        door.identify_blocking(b, folder)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// The project of FOLDER when the table already has it (a read never makes a project). Blocking: runs git.
    fn known(
        &self,
        b: &saman::Blocking,
        folder: &Path,
    ) -> std::io::Result<Option<norn::project::Identity>> {
        let door = self.door.get().ok_or_else(|| {
            std::io::Error::other("the settings have no project door: the hub binds one at start")
        })?;
        door.known_blocking(b, folder)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// These settings are the owner of `settings` on BUS: every change of what is in effect from now on is one change
    /// there, naming `effective`, once it is made (data-flow design §3).
    pub fn publish_to(&self, bus: straumr::Bus) {
        let instance = urdr::new_instance();
        bus.register(
            straumr::StoreId::from(BUS_STORE),
            &instance,
            self.version.load(Ordering::Relaxed),
        );
        if self.bus.set((bus, instance)).is_err() {
            tracing::warn!("the settings publish on a bus already");
        }
    }

    /// The settings files in CONFIG_DIR as KV's last good values allow (no file: the defaults).
    pub fn load(b: &saman::Blocking, config_dir: &std::path::Path, kv: &Kv) -> Loaded {
        load::load(b, config_dir, kv)
    }

    /// Read from CONFIG_DIR, keeping the last good values in RUNTIME (`runtime.db`).
    pub fn open(&self, config_dir: PathBuf, runtime: urdr::Handle) {
        load::attach_config(&self.stack, &config_dir);
        annall::done(self.store.set((config_dir, runtime)), "mod");
    }

    /// The editor's sets are kept in KEPT (`decisions.db`) from now on, and read from it at the first
    /// [`Settings::refresh`]: call it before that. A front without it keeps them in memory only.
    pub fn keep_overrides(&self, kept: urdr::Handle) {
        annall::done(self.decided.set(kept), "settings");
    }

    pub fn current(&self) -> Arc<Current> {
        saman::lock(&self.current).clone()
    }

    /// Ask GIVE for the agent programs of the installed extensions from now on.
    pub fn agents_of_extensions(
        &self,
        give: impl Fn() -> Vec<super::AgentProfile> + Send + Sync + 'static,
    ) {
        annall::done(
            self.extensions.set(ExtensionAgents(Box::new(give))),
            "settings",
        );
    }

    fn extension_profiles(&self) -> Vec<super::AgentProfile> {
        self.extensions.get().map(|e| e.0()).unwrap_or_default()
    }

    /// The agent profile NAME: the user's, else the shipped one, else that of an extension.
    pub fn find_profile(&self, name: &str) -> Option<super::AgentProfile> {
        let cur = self.current();
        let v = &cur.loaded.values;
        v.agents_profiles
            .iter()
            .chain(&defaults().profiles)
            .find(|p| p.name == name)
            .cloned()
            .or_else(|| {
                self.extension_profiles()
                    .into_iter()
                    .find(|p| p.name == name)
            })
    }

    /// Every agent profile: the user's, then the shipped ones that no user profile replaces, then those of extensions
    /// that neither names.
    pub fn all_profiles(&self) -> Vec<super::AgentProfile> {
        let cur = self.current();
        let mut all = cur.loaded.values.agents_profiles.clone();
        for p in &defaults().profiles {
            if !all.iter().any(|a| a.name == p.name) {
                all.push(p.clone());
            }
        }
        for p in self.extension_profiles() {
            if !all.iter().any(|a| a.name == p.name) {
                all.push(p);
            }
        }
        all
    }

    /// The chain of a gateway profile kind (`ai.agent-gateway-chain`): its provider, with the profile's model;
    /// `claude-openrouter` (and `codex-openrouter`, a gateway Codex's, which needs a step that speaks the Responses
    /// API) without a model follows the `agent` role; `kimi-moonshot` and `dsh-deepseek` (Kimi Code's
    /// and DeepSeek Harness's own agents) go to Moonshot and DeepSeek.
    pub fn gateway_chain(&self, p: &super::AgentProfile) -> Vec<(String, Option<String>)> {
        let kind = p.ai.as_deref().unwrap_or_default();
        let one = |id: &str, m: Option<String>| vec![(id.to_string(), m)];
        match kind {
            "claude-openrouter" | "codex-openrouter" if p.model.is_none() => {
                let cur = self.current();
                let roles = &cur.loaded.values.ai_roles;
                let defaults = &defaults().roles;
                roles
                    .iter()
                    .chain(defaults.iter())
                    .find(|r| r.role == "agent")
                    .map(|r| {
                        r.chain
                            .iter()
                            .map(|s| (s.provider.clone(), s.model.clone()))
                            .collect()
                    })
                    .unwrap_or_else(|| one("openrouter", None))
            }
            "claude-openrouter" | "codex-openrouter" => one("openrouter", p.model.clone()),
            "claude-ollama" => one("ollama", None),
            "claude-anthropic" => one("anthropic", None),
            // Kimi Code and DeepSeek Harness on their vendors' Messages APIs; the retired Claude kinds still run
            "kimi-moonshot" | "claude-moonshot" => one("moonshot", p.model.clone()),
            "dsh-deepseek" | "claude-deepseek" => one("deepseek", p.model.clone()),
            _ => Vec::new(),
        }
    }

    /// Whether [`Settings::open`] was called (the hub; a test front has no config folder).
    pub fn is_open(&self) -> bool {
        self.store.get().is_some()
    }

    /// The stack, for the code that reads a level or its provenance itself (`settings/explain`).
    pub fn stack(&self) -> &skipan::Settings {
        &self.stack
    }

    /// Serve the project of ROOT (a worktree): its `.drgnx/settings.toml` becomes the `project` level and the config
    /// folder's `projects/<id>/settings.toml` the `project-local` level of the project's id, which is returned with
    /// the notices of the problems this read found.  Another worktree of one repository shares the id and the
    /// project-local file; the `project` level follows the worktree served last.  Blocking: runs git and reads the
    /// files.
    pub fn serve(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<(String, Vec<Value>)> {
        let who = self.identify(b, root)?;
        self.serve_as(b, who, root)
    }

    /// [`Settings::serve`] of ROOT, a checkout of the project WHO.
    fn serve_as(
        &self,
        b: &saman::Blocking,
        who: norn::project::Identity,
        root: &Path,
    ) -> std::io::Result<(String, Vec<Value>)> {
        let (main, id) = (who.root, who.id);
        let served = Served {
            worktree: eitri::fs::canonicalize(b, root)?,
            local: self
                .store
                .get()
                .map(|(dir, _)| dir.join(load::PROJECTS_DIR).join(&id).join(load::FILE)),
            main,
        };
        let attach = |level, path: PathBuf| {
            self.stack
                .attach_project(level, &id, &served.worktree, path)
                .map_err(|e| std::io::Error::other(e.to_string()))
        };
        attach(skipan::Level::Project, served.project_file())?;
        if let Some(local) = &served.local {
            attach(skipan::Level::ProjectLocal, local.clone())?;
        }
        saman::lock(&self.served).insert(id.clone(), served);
        self.served_moved.notify_one();
        let before = self.current().loaded.problems.clone();
        let stamps = load::stamps(b, self.watched_files());
        let last = saman::lock(&self.last_read).clone();
        let user = self.user_file();
        let (read, waits) = load::reload(b, &self.stack, user.as_deref(), &last, &self.writing);
        *saman::lock(&self.last_read) = read;
        self.took(stamps, &waits);
        self.recompute();
        let notices = self
            .current()
            .loaded
            .problems
            .iter()
            .filter(|p| !before.contains(p))
            .map(notice)
            .collect();
        Ok((id, notices))
    }

    /// The project id PROJECT names: a served project's id, or the root (its worktree or main checkout) of one, as
    /// the id; any other name stays as it is.
    fn project_key(&self, project: Option<&str>) -> Option<String> {
        let p = project?;
        let served = saman::lock(&self.served);
        let folders = served
            .iter()
            .map(|(id, s)| (id.as_str(), s.worktree.as_path(), s.main.as_path()));
        Some(view::key_of(p, folders))
    }

    /// The files were read when their stamps were NOW, less those that WAITS names: such a file keeps the stamp of the text
    /// that is in use, so the end of its write is a change.
    fn took(&self, mut now: load::Stamps, waits: &[PathBuf]) {
        let mut stamps = saman::lock(&self.stamps);
        for w in waits {
            match stamps.get(w) {
                Some(old) => now.insert(w.clone(), *old),
                None => now.remove(w),
            };
        }
        *stamps = now;
    }

    /// Whether a file with the stamps NOW is not the one last taken. A file that is being written does not count yet.
    fn stamps_differ(&self, now: &load::Stamps) -> bool {
        let differ: Vec<&PathBuf> = {
            let taken = saman::lock(&self.stamps);
            now.iter()
                .filter(|(p, s)| taken.get(*p) != Some(*s))
                .map(|(p, _)| p)
                .collect()
        };
        differ.into_iter().any(|p| !self.writing.open(p))
    }

    /// Where the hub's watch of the settings files' folders tells what it hears, before it wakes the reader.
    pub fn writing(&self) -> &Arc<Writing> {
        &self.writing
    }

    /// Every file the stack reads: the user's, the machine's and each served project's two. The hub watches their
    /// folders, so an edit is applied when the OS says it happened.
    pub fn watched_files(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .store
            .get()
            .map(|(dir, _)| {
                [load::FILE, load::MACHINE_FILE]
                    .map(|f| dir.join(f))
                    .to_vec()
            })
            .unwrap_or_default();
        for s in saman::lock(&self.served).values() {
            paths.push(s.project_file());
            paths.extend(s.local.clone());
        }
        paths
    }

    /// Told when a project is served: the files [`Settings::watched_files`] names changed. A told watcher looks again.
    pub fn served_moved(&self) -> &tokio::sync::Notify {
        &self.served_moved
    }

    /// Set KEY at the `project-local` level of the served project PROJECT (its id).  The file is made on the first
    /// set, with a `# root = "…"` comment that tells the folders apart.
    pub fn set_project_local(
        &self,
        b: &saman::Blocking,
        project: &str,
        key: &str,
        value: Value,
    ) -> villa::Result<()> {
        let served = saman::lock(&self.served).get(project).cloned();
        let Some(Served {
            main,
            local: Some(local),
            ..
        }) = served
        else {
            return Err(villa::Error::refused(format!(
                "The project {project} has no project-local file: it is not served, or the hub has no config folder."
            )));
        };
        if !eitri::fs::present(b, &local) {
            if let Some(parent) = local.parent() {
                eitri::fs::create_dir_all(b, parent)
                    .map_err(|e| villa::Error::refused(format!("{}: {e}", parent.display())))?;
            }
            let header = format!("# root = {}\n", json!(main.to_string_lossy()));
            eitri::replace_file(b, &local, header.as_bytes())
                .map_err(|e| villa::Error::refused(format!("{}: {e}", local.display())))?;
        }
        self.stack
            .set_scoped(b, key, value, skipan::Level::ProjectLocal, project)
    }

    /// The project-local file of the project with ID (none: the hub has no config folder).
    fn local_file(&self, id: &str) -> Option<PathBuf> {
        self.store
            .get()
            .map(|(dir, _)| dir.join(load::PROJECTS_DIR).join(id).join(load::FILE))
    }

    /// KEY in the project-local file of the project with ID, read from the file itself (the project need not be served).
    fn local_value_of(&self, b: &saman::Blocking, id: &str, key: &str) -> Option<Value> {
        let text = eitri::read_string(b, &self.local_file(id)?, load::MAX_BYTES).ok()?;
        super::at(&skipan::parse_toml(&text).ok()?, key).cloned()
    }

    /// KEY in the project-local file of the project of ROOT (a folder that is gone is its own project), read from the
    /// file itself. Blocking: runs git.
    pub fn project_local_value(
        &self,
        b: &saman::Blocking,
        root: &Path,
        key: &str,
    ) -> Option<Value> {
        self.local_value_of(b, &self.known(b, root).ok()??.id, key)
    }

    /// Set KEY at the `project-local` level of the project of ROOT, serving that level first when no worktree of the
    /// project was served (the folder need not exist: a deleted root's settings are kept by its own path). Blocking.
    pub fn set_project_local_for_root(
        &self,
        b: &saman::Blocking,
        root: &Path,
        key: &str,
        value: Value,
    ) -> villa::Result<()> {
        let who = self
            .identify(b, root)
            .map_err(|e| villa::Error::refused(format!("{}: {e}", root.display())))?;
        let (main, id) = (who.root, who.id);
        if !saman::lock(&self.served).contains_key(&id) {
            let local = self.local_file(&id).ok_or_else(|| {
                villa::Error::refused("The hub has no config folder, so no project-local file.")
            })?;
            self.stack
                .attach_project(skipan::Level::ProjectLocal, &id, &main, local.clone())
                .map_err(|e| villa::Error::refused(e.to_string()))?;
            saman::lock(&self.served).insert(
                id.clone(),
                Served {
                    worktree: main.clone(),
                    main,
                    local: Some(local),
                },
            );
        }
        self.set_project_local(b, &id, key, value)
    }

    /// The folders whose project-local file turns `records.adopt` off, by the `# root = "…"` line the file starts with.
    /// Blocking: reads the files.
    pub fn forgotten_roots(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        let Some((dir, _)) = self.store.get() else {
            return Vec::new();
        };
        let Ok(entries) = eitri::fs::read_dir(b, dir.join(load::PROJECTS_DIR)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let Ok(text) = eitri::read_string(b, &e.path().join(load::FILE), load::MAX_BYTES)
            else {
                continue;
            };
            let off = skipan::parse_toml(&text)
                .ok()
                .is_some_and(|d| super::at(&d, "records.adopt") == Some(&Value::Bool(false)));
            // the comment the file was made with (a later edit may put keys above it)
            let root = text
                .lines()
                .find_map(|l| l.strip_prefix("# root = "))
                .and_then(|j| serde_json::from_str::<String>(j).ok());
            if let (true, Some(root)) = (off, root) {
                out.push(PathBuf::from(root));
            }
        }
        out.sort();
        out
    }

    /// Whether ROOT is not for adoption: `records.adopt` is off for its project (any level, when the project is served)
    /// or for a folder above it (the project-local files' `# root` lines). Blocking: runs git and reads the files.
    pub fn adopt_off(&self, b: &saman::Blocking, root: &Path) -> bool {
        // a project the door cannot name has no served levels: only the folders above it count
        let who = self.known(b, root).ok().flatten();
        if let Some(who) = &who
            && saman::lock(&self.served).contains_key(&who.id)
            && !self.values_for(Some(&who.id)).records_adopt
        {
            return true;
        }
        let main = who.map_or_else(|| root.to_path_buf(), |w| w.root);
        self.forgotten_roots(b)
            .iter()
            .any(|f| root.starts_with(f) || main.starts_with(f))
    }

    /// What is in effect now for no project: read again from the stack.
    /// The id of FOLDER's project, served when it was not (so its project files count). Blocking: runs git.
    fn serve_folder(
        &self,
        b: &saman::Blocking,
        folder: &Path,
    ) -> villa::Result<norn::project::Identity> {
        let who = self
            .identify(b, folder)
            .map_err(|e| villa::Error::invalid(format!("{}: {e}", folder.display())))?;
        if !saman::lock(&self.served).contains_key(&who.id) {
            self.serve(b, folder)
                .map_err(|e| villa::Error::invalid(format!("{}: {e}", folder.display())))?;
        }
        Ok(who)
    }

    /// [`Settings::serve_folder`], which identifies with git, only for a folder that was not identified before or that
    /// now holds another repository: a setting is read on each tool call of an agent, inside the hook's limit.
    fn folder_id(&self, b: &saman::Blocking, folder: &Path) -> villa::Result<String> {
        let real = eitri::fs::canonicalize(b, folder).unwrap_or_else(|_| folder.to_path_buf());
        let mark = git_mark(b, &real);
        let known = saman::lock(&self.identified).get(&real).cloned();
        if let Some((then, id)) = known
            && then == mark
            && saman::lock(&self.served).contains_key(&id)
        {
            return Ok(id);
        }
        let who = self.serve_folder(b, folder)?;
        // an answer that git had no part in is a guess: the next read asks again
        if who.git_error.is_none() {
            saman::lock(&self.identified).insert(real, (mark, who.id.clone()));
        }
        Ok(who.id)
    }

    /// Setting KEY's value in effect for FOLDER's project (none: the user's levels only), where it comes from, and
    /// every level whose file sets it, the winner first (`ratatoskr settings get`). A key a repository may not set
    /// is not listed at `project`: the loader skips it. Blocking.
    pub fn explain(
        &self,
        b: &saman::Blocking,
        key: &str,
        folder: Option<&Path>,
    ) -> villa::Result<Explained> {
        if !super::RUNTIME.iter().any(|s| s.name == key) && !self.stack.is_defined(key) {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        }
        let id = folder.map(|f| self.folder_id(b, f)).transpose()?;
        let scope = scope(id.as_deref());
        let snap = self.stack.snapshot();
        let value = snap.value_in(key, &scope)?;
        let from: Vec<String> = snap
            .sources_in(key, &scope)?
            .iter()
            .map(ToString::to_string)
            .collect();
        let from = from.join(", joined with ");
        let mut layers = Vec::new();
        let mut push = |level: &'static str, path: Option<PathBuf>| {
            let Some(path) = path else { return };
            let Ok(text) = eitri::read_string(b, &path, load::MAX_BYTES) else {
                return;
            };
            let Ok(doc) = skipan::parse_toml(&text) else {
                return;
            };
            if let Some(v) = super::at(&doc, key) {
                layers.push(LayerValue {
                    level,
                    value: v.clone(),
                    file: Some(path),
                });
            }
        };
        if let Some(id) = &id {
            push("project-local", self.local_file(id));
            let repo_may = trust::CLASSES
                .iter()
                .find(|(k, ..)| *k == key)
                .is_none_or(|(_, t, _)| *t != trust::Trust::Deny);
            if repo_may {
                let worktree = saman::lock(&self.served)
                    .get(id)
                    .map(|s| s.worktree.clone());
                push("project", worktree.map(|w| w.join(load::PROJECT_FILE)));
            }
        }
        let dir = self.store.get().map(|(dir, _)| dir.clone());
        push("machine", dir.as_ref().map(|d| d.join(load::MACHINE_FILE)));
        push("user", dir.as_ref().map(|d| d.join(load::FILE)));
        if let Some(v) = skipan::parse_toml(super::DEFAULTS)
            .ok()
            .and_then(|d| super::at(&d, key).cloned())
        {
            layers.push(LayerValue {
                level: "default",
                value: v,
                file: None,
            });
        }
        Ok(Explained {
            value,
            from,
            layers,
        })
    }

    /// Set setting KEY to VALUE in the file of LEVEL (`user`, `machine`, `project` or `project-local`; the last two
    /// for FOLDER's project) and the file written. The value must decode as the setting's own value; `project` refuses
    /// a key a repository may not set, with the reason. Blocking.
    pub fn set_level(
        &self,
        b: &saman::Blocking,
        key: &str,
        value: Value,
        level: &str,
        folder: Option<&Path>,
    ) -> villa::Result<PathBuf> {
        // a runtime setting decodes by its own decoder here; an editor setting (the shipped `[[setting]]` tables) is
        // checked by the definition the stack holds, when the value is set below
        if super::RUNTIME.iter().any(|s| s.name == key) {
            overrides::from_json(key, &value, &mut super::RuntimeValues::default()).map_err(
                |r| {
                    villa::Error::invalid(if r.path.is_empty() {
                        format!("{key}: {}", r.message)
                    } else {
                        format!("{key}: {}: {}", r.path, r.message)
                    })
                },
            )?;
            if key == super::STYLE_KEY {
                let name = value.as_str().unwrap_or_default();
                super::check_style(b, name)
                    .map_err(|e| villa::Error::invalid(format!("{key}: {}", e.message())))?;
            }
        } else if !self.stack.is_defined(key) {
            return Err(villa::Error::not_found(format!(
                "There is no setting `{key}`."
            )));
        }
        let need_folder = || {
            folder
                .ok_or_else(|| villa::Error::invalid(format!("The {level} level needs --project.")))
        };
        let dir = || {
            self.store
                .get()
                .map(|(d, _)| d.clone())
                .ok_or_else(|| villa::Error::refused("The hub has no config folder."))
        };
        // a fresh install has no config folder until the first file is written
        let made = |dir: PathBuf| {
            eitri::fs::create_dir_all(b, &dir)
                .map(|()| dir.clone())
                .map_err(|e| villa::Error::refused(format!("{}: {e}", dir.display())))
        };
        match level {
            "user" => {
                let dir = made(dir()?)?;
                self.stack.set(b, key, value, skipan::Level::User)?;
                Ok(dir.join(load::FILE))
            }
            "machine" => {
                let dir = made(dir()?)?;
                self.stack.set(b, key, value, skipan::Level::Machine)?;
                Ok(dir.join(load::MACHINE_FILE))
            }
            "project-local" => {
                let folder = need_folder()?;
                self.set_project_local_for_root(b, folder, key, value)?;
                let id = self
                    .identify(b, folder)
                    .map_err(|e| villa::Error::refused(format!("{}: {e}", folder.display())))?
                    .id;
                self.local_file(&id)
                    .ok_or_else(|| villa::Error::refused("The hub has no config folder."))
            }
            "project" => {
                let folder = need_folder()?;
                if let Some((_, trust::Trust::Deny, why)) =
                    trust::CLASSES.iter().find(|(k, ..)| *k == key)
                {
                    return Err(villa::Error::refused(format!(
                        "{key} may not be set in a repository's file ({why}); set it at the project-local level, which is yours."
                    )));
                }
                let id = self.serve_folder(b, folder)?.id;
                let worktree = saman::lock(&self.served)
                    .get(&id)
                    .map(|s| s.worktree.clone())
                    .ok_or_else(|| villa::Error::refused("The project is not served."))?;
                let file = worktree.join(load::PROJECT_FILE);
                if let Some(parent) = file.parent() {
                    eitri::fs::create_dir_all(b, parent)
                        .map_err(|e| villa::Error::refused(format!("{}: {e}", parent.display())))?;
                }
                self.stack
                    .set_scoped(b, key, value, skipan::Level::Project, &id)?;
                Ok(file)
            }
            other => Err(villa::Error::invalid(format!(
                "The level is user, machine, project or project-local, not `{other}`."
            ))),
        }
    }

    /// Whether only the user closes the tasks of FOLDER's project (none: the user's own value): the project-local
    /// file's value when it has one, else the user's. Reads the file itself, so the project need not be served, and
    /// the project is the one the table already holds for the folder ([`norn::project::Door::holding`]: a read, no git,
    /// never a write). The folder's real path and the file are read on the `fs` blocking class; never ask it inside
    /// the tracker's transaction.
    pub async fn only_user_closes_in(self: &Arc<Self>, folder: Option<PathBuf>) -> bool {
        const KEY: &str = "work.only-user-closes";
        if let Some(f) = folder
            && let Some(door) = self.door.get()
        {
            let real = saman::blocking::FS
                .run("settings-folder", move |b| {
                    eitri::fs::canonicalize(b, &f).unwrap_or_else(|_| f.clone())
                })
                .await;
            if let Ok(real) = real
                && let Ok(Some(id)) = door.holding(&real).await
            {
                let me = self.clone();
                let local = saman::blocking::FS
                    .run("settings-local", move |b| me.local_value_of(b, &id, KEY))
                    .await;
                if let Ok(Some(Value::Bool(on))) = local {
                    return on;
                }
            }
        }
        self.only_user_closes_default()
    }

    /// The user's own value of "only the user closes tasks" (no project): a read of the settings in memory.
    pub fn only_user_closes_default(&self) -> bool {
        self.values_for(None).work_only_user_closes
    }

    /// Whether only the manager writes the loop's records (`work.loop-records-need-manager`): the user's own value,
    /// read from the settings in memory at each call.
    pub fn loop_records_need_manager(&self) -> bool {
        self.values_for(None).work_loop_records_need_manager
    }

    /// Whether `agents.programs` is `refuse`: the user's own value, read from the settings in memory at each call.
    pub fn refuses_programs(&self) -> bool {
        self.values_for(None).agents_programs == "refuse"
    }

    /// Whether a bound outside manager starts hub-run workers (`agents.outside-manager`): the user's own value, read from
    /// the settings in memory at each call.
    pub fn outside_manager(&self) -> bool {
        self.values_for(None).agents_outside_manager
    }

    /// The gateway's rule for the old tool results of a hub-run agent (`agents.clear-*`), read from the settings in memory
    /// at each call: the trigger in tokens, the newest uses kept, the least a clear must free.
    pub fn clear_rule(&self) -> (u32, u32, u32) {
        let v = self.values_for(None);
        (
            v.agents_clear_trigger,
            v.agents_clear_keep,
            v.agents_clear_at_least,
        )
    }

    /// The calls after which an agent's seen range is sent in full again (`workbench.seen-max-calls`), read from the
    /// settings in memory at each call.
    pub fn workbench_seen_max_calls(&self) -> u64 {
        u64::from(self.values_for(None).workbench_seen_max_calls)
    }

    /// The command `tx check` formats the changed files with (`workbench.format-command`): the user's own value, read from
    /// the settings in memory at each call.
    pub fn workbench_format_command(&self) -> Option<String> {
        self.values_for(None).workbench_format_command
    }

    /// The command `tx check` runs for the project's file rules (`workbench.file-rules-command`): the user's own value, read
    /// from the settings in memory at each call.
    pub fn workbench_file_rules_command(&self) -> Option<String> {
        self.values_for(None).workbench_file_rules_command
    }

    /// Set whether only the user closes tasks: at the `user` level, or in the project-local file of FOLDER's project.
    pub fn set_only_user_closes(
        &self,
        b: &saman::Blocking,
        on: bool,
        folder: Option<&Path>,
    ) -> villa::Result<()> {
        const KEY: &str = "work.only-user-closes";
        match (folder, self.store.get()) {
            (None, None) => Err(villa::Error::refused(
                "The hub has no config folder, so no settings file to write.",
            )),
            // a fresh install has no config folder until the first file is written
            (None, Some((dir, _))) => {
                eitri::fs::create_dir_all(b, dir)
                    .map_err(|e| villa::Error::refused(format!("{}: {e}", dir.display())))?;
                self.stack.set(b, KEY, json!(on), skipan::Level::User)
            }
            (Some(f), _) => self.set_project_local_for_root(b, f, KEY, json!(on)),
        }
    }

    /// Whether a file the stack reads is not the one [`Settings::refresh`] last read (its stamp differs) and no program is
    /// writing it now: what the hub's watch asks at each event, so that only an edit costs a read. False before the first
    /// read. Blocking: stats the files.
    pub fn files_changed(&self, b: &saman::Blocking) -> bool {
        self.read_once.load(Ordering::Relaxed)
            && self.stamps_differ(&load::stamps(b, self.watched_files()))
    }

    /// The user's file (none: no config folder, a test front).
    fn user_file(&self) -> Option<PathBuf> {
        self.store.get().map(|(dir, _)| dir.join(load::FILE))
    }

    fn recompute(&self) {
        // read before the values: a change that comes while they are read is published by the recompute that follows it
        let stack = self.stack.snapshot().generation();
        let read = saman::lock(&self.last_read).clone();
        let loaded = load::assemble(&self.stack, &read);
        let editor = editor_values(&self.stack);
        // the compare, the replace and the publish are one step: another recompute waits for it
        let order = saman::lock(&self.order);
        let moved = {
            let mut cur = saman::lock(&self.current);
            let moved = cur.loaded != loaded || cur.editor != editor;
            *cur = Arc::new(Current { loaded, editor });
            moved
        };
        // a file of one project moves the stack and leaves the values for no project as they were
        let of_a_project = self.published.swap(stack, Ordering::AcqRel) != stack;
        if moved || of_a_project {
            self.transition(&order);
        }
        // a project's set or a served project can change with the values for no project as they were
        self.view_moved.send_modify(|generation| *generation += 1);
    }

    /// What is in effect may have moved for a reader that [`Settings::recompute`] does not know (a project's override): one
    /// more version, one change on the bus. The caller has put the override in place.
    pub fn moved(&self) {
        let order = saman::lock(&self.order);
        self.transition(&order);
    }

    /// What is in effect moved: one more version, one change on the bus (after the new values are in place). ORDER is
    /// the held `order` lock: the version and its publish are one step.
    fn transition(&self, _order: &std::sync::MutexGuard<'_, ()>) {
        let version = self.version.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some((bus, instance)) = self.bus.get() {
            bus.publish(straumr::Change::new(
                straumr::StoreId::from(BUS_STORE),
                instance.clone(),
                version,
                None,
                straumr::Delta::Settings {
                    keys: std::iter::once("effective".to_string()).collect(),
                },
            ));
        }
    }

    /// The runtime values in effect for PROJECT (none: no project): the project's files and overrides over the user's.
    pub fn values_for(&self, project: Option<&str>) -> RuntimeValues {
        let key = self.project_key(project);
        load::values_in(&self.stack.snapshot(), &scope(key.as_deref()))
    }

    /// The branches that a merge of FOLDER's project lands in (`work.integration-branches`), or why they are not known
    /// ([`Settings::values_in`]).
    pub async fn integration_branches_in(
        self: &Arc<Self>,
        folder: &Path,
    ) -> villa::Result<Vec<String>> {
        let v = self.values_in(folder, "work.integration-branches").await?;
        Ok(v.work_integration_branches)
    }

    /// The green runs that prove a flake of FOLDER's project fixed (`work.flake-proof-runs`), or why they are not known
    /// ([`Settings::values_in`]).
    pub async fn flake_proof_runs_in(self: &Arc<Self>, folder: &Path) -> villa::Result<u32> {
        let v = self.values_in(folder, "work.flake-proof-runs").await?;
        Ok(v.work_flake_proof_runs)
    }

    /// The names that the settings of the project WHO are under, after its settings files are read: its id, then the name of
    /// its folder, under which a client may have sent values. A project that nobody asked for yet is served here, so that
    /// its files count for who reads its settings next.
    pub async fn files_read(
        self: &Arc<Self>,
        who: norn::project::Identity,
    ) -> villa::Result<Vec<String>> {
        let folder = who
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let names = std::iter::once(who.id.clone()).chain(folder).collect();
        self.serve_once(who).await?;
        Ok(names)
    }

    /// The project WHO is served from now on, its files read, when it was not. An error for a new folder that git cannot say
    /// anything about: it can be in a project whose settings nobody would see.
    async fn serve_once(self: &Arc<Self>, who: norn::project::Identity) -> villa::Result<()> {
        if let (Some(why), norn::project::State::Provisional(_)) = (&who.git_error, &who.state) {
            return Err(villa::Error::invalid(why.clone()));
        }
        let id = who.id.clone();
        if saman::lock(&self.served).contains_key(&id) {
            return Ok(());
        }
        let me = self.clone();
        let (_, problems) = saman::blocking::FS
            .run("settings-serve", move |b| {
                let root = who.root.clone();
                me.serve_as(b, who, &root)
            })
            .await
            .map_err(|e| villa::Error::internal(e.to_string()))?
            .map_err(|e| villa::Error::io(e.to_string()))?;
        for p in problems {
            tracing::warn!(project = %id, "settings: {p}");
        }
        Ok(())
    }

    /// The runtime values of the project that FOLDER is in, for a reader of KEY. The project is served when it was not,
    /// so that its files count. A folder that is no repository and no project of its own has the values of no project.
    ///
    /// An error is never answered with the values of no project, because a merge would then be judged by the branches of
    /// another project: a folder that matches two projects, a new folder that git cannot say anything about, and a
    /// project's file that is refused or whose entry of KEY is.
    async fn values_in(self: &Arc<Self>, folder: &Path, key: &str) -> villa::Result<RuntimeValues> {
        let unknown = |why: &str| {
            villa::Error::invalid(format!(
                "`{key}` of the project of {} is not known: {why}",
                folder.display()
            ))
        };
        let Some(door) = self.door.get() else {
            return Err(unknown("the hub has no table of projects"));
        };
        let Some(who) = door.identify_repo(folder).await? else {
            return Ok(self.values_for(None));
        };
        let id = who.id.clone();
        self.serve_once(who)
            .await
            .map_err(|e| unknown(&e.to_string()))?;
        // the value and whether a file can say another one are read from one snapshot
        let snap = self.stack.snapshot();
        let at = scope(Some(&id));
        match snap.unread_in(key, &at) {
            Some((skipan::Level::Project | skipan::Level::ProjectLocal, why)) => Err(unknown(why)),
            // a file of the user or the machine keeps its last good value, for every project alike
            _ => Ok(load::values_in(&snap, &at)),
        }
    }

    /// NAME's value in effect for PROJECT (none: global), as JSON of its runtime type, and whether PROJECT has ever
    /// sent its values (phase 6's card asks).  The project's override, else the global one, else the files, else the
    /// shipped default.  None for a name that is not a runtime setting.
    pub fn effective(&self, name: &str, project: Option<&str>) -> Option<(Value, bool)> {
        let key = self.project_key(project);
        let project = key.as_deref();
        let seen = project.is_none_or(|p| saman::lock(&self.overrides).scope(Some(p)).is_some());
        let value = view::effective_in(&self.stack.snapshot(), name, &scope(project))?;
        Some((value, seen))
    }

    /// The value of KEY, a setting of the editor that the hub reads too, at the user's levels; none for a key with no
    /// definition.
    pub fn defined_value(&self, key: &str) -> Option<Value> {
        self.stack.snapshot().value_in(key, &scope(None)).ok()
    }

    /// NAME's value in PROJECT's own set, or none when PROJECT never sent one for it (unlike [`Self::effective`], which
    /// falls back to the global value): a setting a project's value is added to, not put in place of.
    pub fn project_value(&self, name: &str, project: &str) -> Option<Value> {
        let overrides = saman::lock(&self.overrides);
        view::own_value(overrides.scope(Some(project))?, name)
    }

    /// NAME's global value in effect and every project's own value for it (a project that never sent one adds
    /// nothing): what a runner set up for all projects at once needs (a Mac's toolchains).
    pub fn values_everywhere(&self, name: &str) -> Vec<Value> {
        let projects: Vec<String> = {
            let overrides = saman::lock(&self.overrides);
            overrides.projects().map(String::from).collect()
        };
        self.effective(name, None)
            .map(|(v, _)| v)
            .into_iter()
            .chain(projects.iter().filter_map(|p| self.project_value(name, p)))
            .collect()
    }

    /// NAME's value in effect for each project that is served: what tells a reader of all of them that one changed.
    pub fn values_served(&self, name: &str) -> std::collections::BTreeMap<String, Value> {
        let projects: Vec<String> = saman::lock(&self.served).keys().cloned().collect();
        projects
            .into_iter()
            .filter_map(|p| Some((self.effective(name, Some(&p))?.0, p)))
            .map(|(value, p)| (p, value))
            .collect()
    }

    /// The global set of overrides now (empty when the editor never sent one).
    pub fn global_overrides(&self) -> Vec<Override> {
        saman::lock(&self.overrides)
            .scope(None)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }

    /// LIST as the `override` level of the stack for PROJECT (none: every project): the whole set replaces the last.
    /// The stack's write runs on the `FS` class.
    async fn mirror(&self, project: Option<&str>, list: &[Override]) {
        let stack = self.stack.clone();
        let (project, list) = (project.map(str::to_owned), list.to_vec());
        let put = saman::blocking::FS.run("hattr-mirror", move |b| {
            stack.clear_overrides(project.as_deref());
            for o in &list {
                if let Err(e) =
                    stack.set_override(b, &o.name, o.value.clone(), project.as_deref(), &o.source)
                {
                    tracing::warn!("the override of {} does not apply: {e}", o.name);
                }
            }
        });
        if let Err(e) = put.await {
            tracing::warn!("the overrides do not apply: {e}");
        }
    }

    /// `config/settings`: LIST is the whole set of PROJECT (none: global), kept as the last good one.  A name that
    /// is not a runtime setting, a global one in a project's set ([`overrides::PER_PROJECT`]) or a value that does
    /// not fit its type is refused with its path, and nothing changes.
    pub async fn set_overrides(
        self: &Arc<Self>,
        project: Option<&str>,
        list: Vec<Override>,
    ) -> Result<u64, runstav::wire::Error> {
        let key = self.project_key(project);
        let project = key.as_deref();
        check_set(project, &list)?;
        check_set_styles(&list).await?;
        self.store_set(project, list).await
    }

    /// LIST as PROJECT's whole set: kept in `decisions.db`, put on the stack as the `override` level, in effect at once. The
    /// write comes first: when it fails, the call fails, and nothing is put in effect or published. One at a time with
    /// refresh and each other (a job of `turns`): the kept row and memory hold the same last set.
    async fn store_set(
        self: &Arc<Self>,
        project: Option<&str>,
        list: Vec<Override>,
    ) -> Result<u64, runstav::wire::Error> {
        let (me, project) = (self.clone(), project.map(String::from));
        self.turns()
            .run(async move { me.keep_set(project.as_deref(), list).await })
            .await
            .unwrap_or_else(|e| Err(stofn::errors::internal(e.to_string())))
    }

    async fn keep_set(
        &self,
        project: Option<&str>,
        list: Vec<Override>,
    ) -> Result<u64, runstav::wire::Error> {
        if let Some(kept) = self.decided.get()
            && !overrides::keep(kept, project, &list).await
        {
            return Err(stofn::errors::internal(
                "the overrides are not kept: decisions.db did not take the write",
            ));
        }
        let n = list.len() as u64;
        self.mirror(project, &list).await;
        saman::lock(&self.overrides).set(project, list);
        self.recompute();
        Ok(n)
    }

    /// `config/settings` from the editor: like [`Settings::set_overrides`], but an override of a trust key
    /// ([`trust::is_trust_key`]) that changes what is in force is not applied: it is held, and answered as a
    /// [`Pending`] for the user to confirm ([`Settings::confirm`]).  The held value is never stored, so a restart
    /// drops it; the key's value in the set stays as it was until the user allows.  The other keys apply at once.
    pub async fn ask_overrides(
        self: &Arc<Self>,
        project: Option<&str>,
        list: Vec<Override>,
    ) -> Result<Outcome, runstav::wire::Error> {
        let key = self.project_key(project);
        let project = key.as_deref();
        check_set(project, &list)?;
        check_set_styles(&list).await?;
        let stored: Vec<Override> = saman::lock(&self.overrides)
            .scope(project)
            .map(<[_]>::to_vec)
            .unwrap_or_default();
        let (mut applied, mut asked) = (Vec::new(), Vec::new());
        for o in list {
            if trust::is_trust_key(&o.name)
                && !stored
                    .iter()
                    .any(|s| s.name == o.name && s.value == o.value)
            {
                applied.extend(stored.iter().find(|s| s.name == o.name).cloned());
                asked.push(o);
            } else {
                applied.push(o);
            }
        }
        let n = self.store_set(project, applied).await?;
        let mut held = saman::lock(&self.held);
        // a new ask for a key replaces the one still waiting
        held.list.retain(|h| {
            !(h.pending.project.as_deref() == project
                && asked.iter().any(|o| o.name == h.pending.key))
        });
        let mut pending = Vec::new();
        for o in asked {
            let old = self.effective(&o.name, project).map(|(v, _)| v);
            let old_from = self
                .stack
                .snapshot()
                .provenance_in(&o.name, &scope(project))
                .map(|p| p.to_string())
                .unwrap_or_default();
            held.next += 1;
            let p = Pending {
                id: format!("pending-{}", held.next),
                key: o.name,
                old,
                old_from,
                new: o.value,
                origin: o.source,
                project: project.map(String::from),
            };
            held.list.push(Held {
                pending: p.clone(),
                deadline: stund::Deadline::after(eykt::clock::now(), PENDING_WAIT),
            });
            pending.push(p);
        }
        Ok(Outcome {
            applied: n,
            pending,
        })
    }

    /// `config/settings-confirm`: the user's answer to a held override.  Allowed, the value joins the project's (or
    /// the global) set and applies; denied, it is dropped with a notice.  An id nothing waits on (answered, timed
    /// out, or lost in a restart) is refused.
    pub async fn confirm(
        self: &Arc<Self>,
        id: &str,
        allow: bool,
    ) -> Result<Confirmed, runstav::wire::Error> {
        let mut notices = self.expire(eykt::clock::now());
        let taken = {
            let mut held = saman::lock(&self.held);
            held.list
                .iter()
                .position(|h| h.pending.id == id)
                .map(|i| held.list.remove(i))
        };
        let Some(Held {
            pending: p,
            deadline,
        }) = taken
        else {
            return Err(runstav::wire::Error::new(
                runstav::wire::ErrorCode::InvalidParams,
                "nothing waits for that answer: it was answered, timed out or lost in a restart",
            )
            .with_path("id"));
        };
        if allow {
            let mut set: Vec<Override> = saman::lock(&self.overrides)
                .scope(p.project.as_deref())
                .map(<[_]>::to_vec)
                .unwrap_or_default();
            set.retain(|o| o.name != p.key);
            set.push(Override {
                name: p.key.clone(),
                value: p.new.clone(),
                source: p.origin.clone(),
            });
            if let Err(e) = self.store_set(p.project.as_deref(), set).await {
                // the write failed: the override still waits for an answer
                saman::lock(&self.held).list.push(Held {
                    pending: p,
                    deadline,
                });
                return Err(e);
            }
        } else {
            notices.push(refused_notice(&p, "the user denied it"));
        }
        Ok(Confirmed {
            applied: allow,
            notices,
        })
    }

    /// Drop every held override that waited [`PENDING_WAIT`] by NOW: each is a refusal with its notice.
    pub fn expire(&self, now: stund::Instant) -> Vec<Value> {
        let mut held = saman::lock(&self.held);
        let (late, kept): (Vec<Held>, Vec<Held>) = std::mem::take(&mut held.list)
            .into_iter()
            .partition(|h| h.deadline.passed(now));
        held.list = kept;
        late.iter()
            .map(|h| refused_notice(&h.pending, "nobody answered in time"))
            .collect()
    }

    /// The overrides waiting for the user's answer.
    pub fn pending(&self) -> Vec<Pending> {
        saman::lock(&self.held)
            .list
            .iter()
            .map(|h| h.pending.clone())
            .collect()
    }

    /// Read the files again when a stamp changed since the last read (the first time always): the notices of the
    /// problems the last read did not have.  Nothing before [`Settings::open`].
    pub async fn refresh(self: &Arc<Self>) -> Vec<Value> {
        if self.store.get().is_none() {
            return Vec::new();
        }
        // one at a time with the sets of overrides (a job of `turns`)
        let me = self.clone();
        self.turns()
            .run(async move { me.read_again().await })
            .await
            .unwrap_or_default()
    }

    async fn read_again(&self) -> Vec<Value> {
        let Some((_, db)) = self.store.get() else {
            return Vec::new();
        };
        if !self.overrides_loaded.swap(true, Ordering::Relaxed)
            && let Some(decided) = self.decided.get()
        {
            let kept = overrides::Overrides::load(db, decided).await;
            let scopes: Vec<Option<&str>> = std::iter::once(None)
                .chain(kept.projects().map(Some))
                .collect();
            for scope in scopes {
                // a set sent before the first read stays
                let sent = saman::lock(&self.overrides).scope(scope).is_some();
                if !sent && let Some(list) = kept.scope(scope) {
                    self.mirror(scope, list).await;
                    saman::lock(&self.overrides).set(scope, list.to_vec());
                }
            }
        }
        let first = !self.read_once.swap(true, Ordering::Relaxed);
        let before_kept = if first {
            let kv = Kv::from_text(vitni::kv::kv_get(db, load::KV_LAST_GOOD).await.as_deref());
            for (name, text) in &kv.last_good {
                if let Ok(v) = serde_json::from_str::<Value>(text) {
                    annall::done(
                        self.stack.seed(name, v, skipan::Level::User, ""),
                        "seeding a last good value",
                    );
                }
            }
            *saman::lock(&self.kept) = kv.clone();
            kv
        } else {
            saman::lock(&self.kept).clone()
        };
        // the files are stat'ed and read on a blocking class: never on this task's worker
        let watched = self.watched_files();
        let stamps = match eykt::clock::blocking(move |b| load::stamps(b, watched)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("the settings files were not stat'ed: {e}");
                return Vec::new();
            }
        };
        if !first && !self.stamps_differ(&stamps) {
            self.recompute();
            return Vec::new();
        }
        let (stack, writing) = (self.stack.clone(), self.writing.clone());
        let user = self.user_file();
        let last = saman::lock(&self.last_read).clone();
        let read = eykt::clock::blocking(move |b| {
            load::reload(b, &stack, user.as_deref(), &last, &writing)
        });
        let (read, waits) = match read.await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("the settings files were not read: {e}");
                return Vec::new();
            }
        };
        let before = self.current().loaded.problems.clone();
        *saman::lock(&self.last_read) = read;
        self.took(stamps, &waits);
        self.recompute();
        let current = self.current();
        let loaded = &current.loaded;
        if loaded.kv != before_kept {
            vitni::kv::kv_set(db, load::KV_LAST_GOOD, &loaded.kv.to_text()).await;
            *saman::lock(&self.kept) = loaded.kv.clone();
        }
        for p in &loaded.problems {
            tracing::warn!("{}", p.text);
        }
        loaded
            .problems
            .iter()
            .filter(|p| !before.contains(p))
            .map(notice)
            .collect()
    }
}

/// The scope of PROJECT's stack.
fn scope(project: Option<&str>) -> Scope {
    Scope {
        project: project.map(String::from),
        ..Scope::default()
    }
}
