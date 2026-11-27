//! The hub's settings in use: the `skipan` stack with its files, the editor's overrides on top, and what the hub
//! reads from it ([`Current`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use runstav::methods::hub::{SettingsFileState, SettingsStatus};
use serde_json::{Value, json};
use skipan::Scope;

use super::load::{self, FileState, Kv, Loaded, Problem, Stamp};
use super::overrides::{self, Override};
use super::{RuntimeValues, defaults, providers};

/// The last read of the settings files.
#[derive(Debug)]
pub struct Current {
    pub loaded: Loaded,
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
        "severity": "warn",
        "id": format!("settings-{}", problem.setting.unwrap_or("file")),
        "life": "event",
        "text": problem.text,
    })
}

/// A project the hub serves: the worktree its `project` file is read from, the main checkout (the id's path, and
/// the base of its project-local file's header) and where the project-local file is (none without a config folder).
#[derive(Clone, Debug)]
struct Served {
    worktree: PathBuf,
    main: PathBuf,
    local: Option<PathBuf>,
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
    /// What skipan said at the last read of the files.
    reload_problems: Mutex<Vec<String>>,
    /// The stamps of the attached files at the last read.
    stamps: Mutex<Vec<Stamp>>,
    /// The projects the hub serves, by project id ([`Settings::serve`]).
    served: Mutex<BTreeMap<String, Served>>,
    /// The `kv` row of the last good values, as it was written.
    kept: Mutex<Kv>,
    /// The editor's sets (`config/settings`).
    pub(crate) overrides: Mutex<overrides::Overrides>,
    overrides_loaded: AtomicBool,
    read_once: AtomicBool,
    /// One read, or one set of overrides, at a time.
    reading: tokio::sync::Mutex<()>,
    /// The config folder and `runtime.db`, once the server opened it.
    store: OnceLock<(PathBuf, urdr::Handle)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings::new()
    }
}

impl Settings {
    /// The shipped defaults only, until [`Settings::open`] and [`Settings::refresh`].
    pub fn new() -> Settings {
        let d = defaults();
        let values = d.values.clone();
        let (providers, _) = providers::table(&d.presets, &values.ai_providers);
        let initial = Arc::new(Current {
            loaded: Loaded {
                file: FileState::Absent,
                values,
                providers,
                problems: Vec::new(),
                kv: Kv::default(),
            },
        });
        Settings {
            stack: Arc::new(load::build_stack(&Kv::default())),
            current: Mutex::new(initial),
            reload_problems: Mutex::new(Vec::new()),
            stamps: Mutex::new(Vec::new()),
            served: Mutex::new(BTreeMap::new()),
            kept: Mutex::new(Kv::default()),
            overrides: Mutex::new(overrides::Overrides::default()),
            overrides_loaded: AtomicBool::new(false),
            read_once: AtomicBool::new(false),
            reading: tokio::sync::Mutex::new(()),
            store: OnceLock::new(),
        }
    }

    /// The settings files in CONFIG_DIR as KV's last good values allow (no file: the defaults).
    pub fn load(config_dir: &std::path::Path, kv: &Kv) -> Loaded {
        load::load(config_dir, kv)
    }

    /// Read from CONFIG_DIR, keeping the last good values in RUNTIME (`runtime.db`).
    pub fn open(&self, config_dir: PathBuf, runtime: urdr::Handle) {
        load::attach_config(&self.stack, &config_dir);
        stofn::soft::done(self.store.set((config_dir, runtime)), "mod");
    }

    pub fn current(&self) -> Arc<Current> {
        saman::lock(&self.current).clone()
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
    pub fn serve(&self, root: &Path) -> std::io::Result<(String, Vec<Value>)> {
        let (main, id) = crate::project::project_id(root)?;
        let served = Served {
            worktree: std::fs::canonicalize(root)?,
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
        let before = self.current().loaded.problems.clone();
        let problems = self
            .stack
            .reload()
            .unwrap_or_else(|e| vec![format!("the settings did not reload: {e}")]);
        *saman::lock(&self.reload_problems) = problems;
        *saman::lock(&self.stamps) = self.file_stamps();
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
        if served.contains_key(p) {
            return Some(p.to_string());
        }
        let by_root = served
            .iter()
            .find(|(_, s)| s.worktree == Path::new(p) || s.main == Path::new(p));
        Some(by_root.map_or(p, |(id, _)| id.as_str()).to_string())
    }

    /// The stamps of every file the stack reads: the user's, the machine's and each served project's two.
    fn file_stamps(&self) -> Vec<Stamp> {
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
        paths.iter().map(|p| load::stamp(p)).collect()
    }

    /// Set KEY at the `project-local` level of the served project PROJECT (its id).  The file is made on the first
    /// set, with a `# root = "…"` comment that tells the folders apart.
    pub fn set_project_local(&self, project: &str, key: &str, value: Value) -> villa::Result<()> {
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
        if !local.exists() {
            if let Some(parent) = local.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| villa::Error::refused(format!("{}: {e}", parent.display())))?;
            }
            let header = format!("# root = {}\n", json!(main.to_string_lossy()));
            eitri::replace_file(&local, header.as_bytes())
                .map_err(|e| villa::Error::refused(format!("{}: {e}", local.display())))?;
        }
        self.stack
            .set_scoped(key, value, skipan::Level::ProjectLocal, project)
    }

    /// What is in effect now for no project: read again from the stack.
    fn recompute(&self) {
        let problems = saman::lock(&self.reload_problems).clone();
        let user = self.store.get().map(|(dir, _)| dir.join(load::FILE));
        let loaded = load::assemble(&self.stack, user.as_deref(), problems);
        *saman::lock(&self.current) = Arc::new(Current { loaded });
    }

    /// The runtime values in effect for PROJECT (none: no project): the project's files and overrides over the user's.
    pub fn values_for(&self, project: Option<&str>) -> RuntimeValues {
        let key = self.project_key(project);
        load::values_in(&self.stack.snapshot(), &scope(key.as_deref()))
    }

    /// NAME's value in effect for PROJECT (none: global), as JSON of its runtime type, and whether PROJECT has ever
    /// sent its values (phase 6's card asks).  The project's override, else the global one, else the files, else the
    /// shipped default.  None for a name that is not a runtime setting.
    pub fn effective(&self, name: &str, project: Option<&str>) -> Option<(Value, bool)> {
        let key = self.project_key(project);
        let project = key.as_deref();
        let seen = project.is_none_or(|p| saman::lock(&self.overrides).scope(Some(p)).is_some());
        let raw = self.stack.snapshot().value_in(name, &scope(project)).ok()?;
        let mut values = RuntimeValues::default();
        overrides::from_json(name, &raw, &mut values).ok()?;
        Some((overrides::to_json(name, &values)?, seen))
    }

    /// NAME's value in PROJECT's own set, or none when PROJECT never sent one for it (unlike [`Self::effective`], which
    /// falls back to the global value): a setting a project's value is added to, not put in place of.
    pub fn project_value(&self, name: &str, project: &str) -> Option<Value> {
        let overrides = saman::lock(&self.overrides);
        overrides
            .scope(Some(project))?
            .iter()
            .rev()
            .find(|o| o.name == name)
            .map(|o| o.value.clone())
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

    /// The global set of overrides now (empty when the editor never sent one).
    pub fn global_overrides(&self) -> Vec<Override> {
        saman::lock(&self.overrides)
            .scope(None)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }

    /// LIST as the `override` level of the stack for PROJECT (none: every project): the whole set replaces the last.
    fn mirror(&self, project: Option<&str>, list: &[Override]) {
        self.stack.clear_overrides(project);
        for o in list {
            if let Err(e) = self
                .stack
                .set_override(&o.name, o.value.clone(), project, &o.source)
            {
                tracing::warn!("the override of {} does not apply: {e}", o.name);
            }
        }
    }

    /// `config/settings`: LIST is the whole set of PROJECT (none: global), kept as the last good one.  A name that
    /// is not a runtime setting, a global one in a project's set ([`overrides::PER_PROJECT`]) or a value that does
    /// not fit its type is refused with its path, and nothing changes.
    pub async fn set_overrides(
        &self,
        project: Option<&str>,
        list: Vec<Override>,
    ) -> Result<u64, runstav::wire::Error> {
        let key = self.project_key(project);
        let project = key.as_deref();
        if project == Some("global") {
            return Err(runstav::wire::Error {
                code: runstav::wire::ErrorCode::InvalidParams,
                message: "global is the name of the global set, not a project".into(),
                path: Some("project".into()),
            });
        }
        if let Err((i, why)) = overrides::validate(&list, project.is_some()) {
            return Err(runstav::wire::Error {
                code: runstav::wire::ErrorCode::InvalidParams,
                message: why.message,
                path: Some(format!("overrides[{i}].{}", why.path)),
            });
        }
        // one at a time with refresh and each other: the kv row and memory hold the same last set
        let _one = self.reading.lock().await;
        if let Some((_, db)) = self.store.get() {
            vitni::kv::kv_set(db, &overrides::kv_key(project), &overrides::to_text(&list)).await;
        }
        let n = list.len() as u64;
        self.mirror(project, &list);
        saman::lock(&self.overrides).set(project, list);
        self.recompute();
        Ok(n)
    }

    /// Read the files again when a stamp changed since the last read (the first time always): the notices of the
    /// problems the last read did not have.  Nothing before [`Settings::open`].
    pub async fn refresh(&self) -> Vec<Value> {
        let Some((_, db)) = self.store.get() else {
            return Vec::new();
        };
        let _one = self.reading.lock().await;
        if !self.overrides_loaded.swap(true, Ordering::Relaxed) {
            let kept = overrides::Overrides::load(db).await;
            let scopes: Vec<Option<&str>> = std::iter::once(None)
                .chain(kept.projects().map(Some))
                .collect();
            for scope in scopes {
                // a set sent before the first read stays
                let sent = saman::lock(&self.overrides).scope(scope).is_some();
                if !sent && let Some(list) = kept.scope(scope) {
                    self.mirror(scope, list);
                    saman::lock(&self.overrides).set(scope, list.to_vec());
                }
            }
        }
        let first = !self.read_once.swap(true, Ordering::Relaxed);
        let before_kept = if first {
            let kv = Kv::from_text(vitni::kv::kv_get(db, load::KV_LAST_GOOD).await.as_deref());
            for (name, text) in &kv.last_good {
                if let Ok(v) = serde_json::from_str::<Value>(text) {
                    stofn::soft::done(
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
        let stamps = self.file_stamps();
        if !first && *saman::lock(&self.stamps) == stamps {
            self.recompute();
            return Vec::new();
        }
        let stack = self.stack.clone();
        let problems = match eykt::clock::blocking(move || stack.reload()).await {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => vec![format!("the settings did not reload: {e}")],
            Err(e) => {
                tracing::warn!("the settings files were not read: {e}");
                return Vec::new();
            }
        };
        let before = self.current().loaded.problems.clone();
        *saman::lock(&self.reload_problems) = problems;
        *saman::lock(&self.stamps) = stamps;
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
