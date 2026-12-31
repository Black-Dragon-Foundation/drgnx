//! stig (*stígr*, a path): the editor's directories (docs/develop/standards/paths.md).
//!
//! [`config`], [`state`], [`cache`], [`data`] and [`runtime`] come from XDG (`XDG_CONFIG_HOME` …, else under `HOME`),
//! each ending in `drgnx`, plus the profile as a subfolder when it is not the default: `DRGNX_PROFILE=dev` gives
//! `~/.config/drgnx/dev`, so a dev build never touches the user's own files. `DRGNX_CONFIG_DIR` and `DRGNX_DATA_DIR`
//! (absolute) name the config and data folder themselves, as they are. A test calls [`init_for_test`] (raun's
//! sandbox does) and every directory is under its temp root, with the `test` profile.
//!
//! This crate owns the `paths` standard: nothing else reads `HOME` or an `XDG_` variable. It also holds the one list of
//! the names of secret files ([`secret`]).

mod env;
pub mod places;
pub mod secret;

pub use env::{Env, Xdg, var, var_os, vars};

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

/// Which install's files: the user's (`default`), a development build's (`dev`) or a test's (`test`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Default,
    Dev,
    Test,
}

impl Profile {
    /// The profile's name, as `DRGNX_PROFILE` and `--profile` say it.
    pub const fn name(self) -> &'static str {
        match self {
            Profile::Default => "default",
            Profile::Dev => "dev",
            Profile::Test => "test",
        }
    }

    fn subfolder(self) -> Option<&'static str> {
        match self {
            Profile::Default => None,
            Profile::Dev => Some("dev"),
            Profile::Test => Some("test"),
        }
    }
}

/// The resolved directories.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub profile: Profile,
    pub config: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
    pub data: PathBuf,
    pub runtime: PathBuf,
}

impl Dirs {
    /// The directories from the environment LOOKUP gives (this process's, for [`config`] and the rest). A relative XDG
    /// value is ignored (the XDG spec). An unknown `DRGNX_PROFILE` is refused rather than read as the default.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> villa::Result<Dirs> {
        let profile = match lookup("DRGNX_PROFILE").as_ref().and_then(|v| v.to_str()) {
            None | Some("" | "default") => Profile::Default,
            Some("dev") => Profile::Dev,
            Some("test") => Profile::Test,
            Some(other) => {
                return Err(villa::Error::invalid(format!(
                    "DRGNX_PROFILE is `{other}`: it must be default, dev or test."
                )));
            }
        };
        let absolute = |var: &str| lookup(var).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = absolute("HOME");
        let base = |var: &str, under_home: &str| -> villa::Result<PathBuf> {
            absolute(var)
                .or_else(|| home.as_ref().map(|h| h.join(under_home)))
                .ok_or_else(|| {
                    villa::Error::unavailable(
                        "The editor's folders can't be found: neither HOME nor XDG is set.",
                    )
                    .with_detail(format!("{var} and HOME are unset or relative"))
                })
        };
        let finish = |p: PathBuf| {
            let p = p.join("drgnx");
            match profile.subfolder() {
                Some(s) => p.join(s),
                None => p,
            }
        };
        // `DRGNX_CONFIG_DIR` and `DRGNX_DATA_DIR` name the folder itself (an absolute value; no `drgnx` or profile under it)
        let own = |var: &str| absolute(var);
        let state = base("XDG_STATE_HOME", ".local/state")?;
        Ok(Dirs {
            profile,
            config: match own("DRGNX_CONFIG_DIR") {
                Some(p) => p,
                None => finish(base("XDG_CONFIG_HOME", ".config")?),
            },
            cache: finish(base("XDG_CACHE_HOME", ".cache")?),
            data: match own("DRGNX_DATA_DIR") {
                Some(p) => p,
                None => finish(base("XDG_DATA_HOME", ".local/share")?),
            },
            runtime: finish(absolute("XDG_RUNTIME_DIR").unwrap_or_else(|| state.join("run"))),
            state: finish(state),
        })
    }

    /// Every directory under ROOT, with the test profile.
    pub fn under(root: &Path) -> Dirs {
        let d = |name: &str| root.join(name).join("drgnx").join("test");
        Dirs {
            profile: Profile::Test,
            config: d("config"),
            state: d("state"),
            cache: d("cache"),
            data: d("data"),
            runtime: d("run"),
        }
    }
}

static FROM_ENV: OnceLock<&'static Dirs> = OnceLock::new();
static FOR_TEST: RwLock<Option<&'static Dirs>> = RwLock::new(None);

fn current() -> &'static Dirs {
    if let Some(d) = *FOR_TEST.read().unwrap_or_else(|e| e.into_inner()) {
        return d;
    }
    FROM_ENV.get_or_init(|| {
        let dirs = Dirs::from_lookup(|k| std::env::var_os(k))
            .unwrap_or_else(|e| panic!("{e} ({})", e.detail().unwrap_or("")));
        Box::leak(Box::new(dirs))
    })
}

/// The test's directories, until [`reset_for_test`]: every one under ROOT, profile `test`. Process-wide (one test per
/// process under nextest; raun's sandbox serialises the tests of one process).
pub fn init_for_test(root: &Path) {
    let dirs: &'static Dirs = Box::leak(Box::new(Dirs::under(root)));
    *FOR_TEST.write().unwrap_or_else(|e| e.into_inner()) = Some(dirs);
}

/// Back to the environment's directories.
pub fn reset_for_test() {
    *FOR_TEST.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The variable that the `agent-sandbox` stage sets: there, a test of the sandbox must run.
pub const SANDBOX_LANE_VAR: &str = "DRGNX_TEST_SANDBOX_LANE";

/// For tests. A test that returns early because this machine lacks a layer of the sandbox (Landlock, bubblewrap) calls
/// this first, with why: elsewhere it does nothing, and in the `agent-sandbox` stage it is a failure, because a green
/// test there means that it ran. xtask's `drgnx_pack` checks that each module that calls it is named in the stage.
#[track_caller]
pub fn layer_missing(why: &str) {
    assert!(var_os(SANDBOX_LANE_VAR).is_none(), "{why}");
}

/// The name of the variable a child process needs to find its own home (a toolchain, a compiler cache). It is passed
/// through to the child by name and never read here: the editor's own directories come from the functions below.
pub const HOME_VAR: &str = "HOME";
/// The name of the variable that holds the system's runtime directory (`XDG_RUNTIME_DIR`): where a Wayland compositor
/// puts its socket, for a child process to be pointed at another one. Not drgnx's own [`runtime`] folder.
pub const SYSTEM_RUNTIME_VAR: &str = "XDG_RUNTIME_DIR";
/// The name of the variable that holds the system's data search path (`XDG_DATA_DIRS`): where a tool the editor runs
/// (a Jupyter kernel) finds the kernels and data other programs installed. Passed through by name, never read as drgnx's.
pub const SYSTEM_DATA_DIRS_VAR: &str = "XDG_DATA_DIRS";
/// The name of the variable that holds the system's config search path (`XDG_CONFIG_DIRS`), as [`SYSTEM_DATA_DIRS_VAR`].
pub const SYSTEM_CONFIG_DIRS_VAR: &str = "XDG_CONFIG_DIRS";
/// The variables that decide where [`config`], [`state`], [`cache`], [`data`] and [`runtime`] are: a process of this
/// program that must find the same folders gets them by name.
pub const DIR_VARS: &[&str] = &[
    HOME_VAR,
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    SYSTEM_RUNTIME_VAR,
];
/// The name of the variable that names the desktop of this login (`XDG_CURRENT_DESKTOP`): one or more names with `:`
/// between them, the general one last (`ubuntu:GNOME`).
pub const DESKTOP_VAR: &str = "XDG_CURRENT_DESKTOP";

/// The desktop's word that this process may bring a window to the front.
pub const ACTIVATION_VAR: &str = "XDG_ACTIVATION_TOKEN";

/// The system's runtime directory (see [`SYSTEM_RUNTIME_VAR`]), when the environment gives an absolute one.
pub fn system_runtime_dir() -> Option<PathBuf> {
    system_runtime_dir_from(|k| std::env::var_os(k))
}

/// [`system_runtime_dir`] from any environment: a relative value is ignored (the XDG spec).
pub fn system_runtime_dir_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    lookup(SYSTEM_RUNTIME_VAR)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The variable that names the GPU driver's shader cache folder (Mesa's). Without it, Mesa writes
/// `~/.cache/mesa_shader_cache`, outside the editor's folders.
pub const DRIVER_CACHE_VAR: &str = "MESA_SHADER_CACHE_DIR";

/// The folder [`DRIVER_CACHE_VAR`] is to name for the editor whose folders are DIRS: `driver` in its cache folder, or
/// nothing when LOOKUP's environment already has the variable (set by the user: it wins, empty or not).
pub fn driver_cache_from(
    dirs: &Dirs,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    match lookup(DRIVER_CACHE_VAR) {
        Some(_) => None,
        None => Some(dirs.cache.join("driver")),
    }
}

/// Point [`DRIVER_CACHE_VAR`] at this process's [`driver_cache_from`] folder, unless the user set the variable. Called
/// once at the start of `main`, after the profile is chosen and before any driver loads.
///
/// # Safety
///
/// No other thread may run: it changes this process's environment (`std::env::set_var`).
pub unsafe fn own_driver_cache() {
    if let Some(dir) = driver_cache_from(current(), |k| std::env::var_os(k)) {
        // SAFETY: the caller guarantees that this is the process's only thread.
        unsafe { std::env::set_var(DRIVER_CACHE_VAR, dir) };
    }
}

pub fn profile() -> Profile {
    current().profile
}

/// This process's folders with profile NAME instead of `DRGNX_PROFILE`'s (`drgnx --profile NAME`), chosen before any
/// folder is read. `Conflict` once one was; `Invalid` for a name that is not a profile.
pub fn use_profile(name: &str) -> villa::Result<()> {
    let dirs = Dirs::from_lookup(|k| {
        if k == "DRGNX_PROFILE" {
            Some(name.into())
        } else {
            std::env::var_os(k)
        }
    })?;
    FROM_ENV.set(Box::leak(Box::new(dirs))).map_err(|_| {
        villa::Error::conflict("The editor's folders were read before the profile was chosen.")
    })
}

/// Settings and keys the user writes (`$XDG_CONFIG_HOME/drgnx[/profile]`).
pub fn config() -> &'static Path {
    &current().config
}

/// State the editor keeps across runs: logs, history, sessions (`$XDG_STATE_HOME/drgnx[/profile]`).
pub fn state() -> &'static Path {
    &current().state
}

/// What can be rebuilt (`$XDG_CACHE_HOME/drgnx[/profile]`).
pub fn cache() -> &'static Path {
    &current().cache
}

/// Data the editor installs: packs, grammars, models (`$XDG_DATA_HOME/drgnx[/profile]`).
pub fn data() -> &'static Path {
    &current().data
}

/// Sockets and locks for this login (`$XDG_RUNTIME_DIR/drgnx[/profile]`, else `$XDG_STATE_HOME/run/drgnx[/profile]`).
pub fn runtime() -> &'static Path {
    &current().runtime
}
