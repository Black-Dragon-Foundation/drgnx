//! An environment as a value: the variables a path rule reads and the uid it runs as, so a rule is tested against any
//! environment and never against this process's. [`Env::process`] is the one reader of the real one.

use std::collections::BTreeMap;

use crate::HOME_VAR;

/// The XDG base directories (`XDG_*_HOME`, `XDG_RUNTIME_DIR`), each with its variable's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Xdg {
    Data,
    Config,
    State,
    Cache,
    Runtime,
}

impl Xdg {
    /// The name of the variable that holds this directory.
    pub const fn var(self) -> &'static str {
        match self {
            Xdg::Data => "XDG_DATA_HOME",
            Xdg::Config => "XDG_CONFIG_HOME",
            Xdg::State => "XDG_STATE_HOME",
            Xdg::Cache => "XDG_CACHE_HOME",
            Xdg::Runtime => crate::SYSTEM_RUNTIME_VAR,
        }
    }
}

/// The variable NAME of this process's environment, read now (no cache). None when it is not set or its value is not
/// UTF-8 (`var_os` has the raw value). The one reader of the process environment for every crate but stig.
pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The variable NAME of this process's environment as the system holds it, read now. None when it is not set.
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name)
}

/// Every variable of this process's environment as the system holds it, read now.
pub fn vars() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os().collect()
}

/// The environment a path rule sees (only the variables the rule reads matter) and the uid it runs as.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub vars: BTreeMap<String, String>,
    pub uid: u32,
}

impl Env {
    pub fn new(vars: &[(&str, &str)], uid: u32) -> Env {
        Env {
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            uid,
        }
    }

    /// This process's own environment and effective uid.
    pub fn process() -> Env {
        Env {
            vars: std::env::vars_os()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
            uid: rustix::process::geteuid().as_raw(),
        }
    }

    /// This environment with the profile P: the folders it names are the profile's, as `drgnx --profile NAME` chose them
    /// for this process (that choice is in [`crate::profile`], not in the process's environment).
    pub fn with_profile(mut self, p: crate::Profile) -> Env {
        self.vars
            .insert("DRGNX_PROFILE".to_string(), p.name().to_string());
        self
    }

    /// The variable NAME's value, set or not.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// The value of NAME when it begins with "/", else nothing (unset, empty, relative and "~/..." all mean the
    /// default).
    pub fn absolute(&self, name: &str) -> Option<&str> {
        self.get(name).filter(|v| v.starts_with('/'))
    }

    /// `HOME`, as it is set (absolute or not).
    pub fn home(&self) -> Option<&str> {
        self.get(HOME_VAR)
    }

    /// The absolute value of the XDG variable for WHICH.
    pub fn xdg(&self, which: Xdg) -> Option<&str> {
        self.absolute(which.var())
    }

    /// The user's own command folder: `XDG_BIN_HOME` when it is absolute, else `<home>/.local/bin` (the XDG base-directory
    /// text names no variable for it; this is the folder every user-level installer shares). None with no home.
    pub fn bin_home(&self) -> Option<std::path::PathBuf> {
        match self.absolute("XDG_BIN_HOME") {
            Some(d) => Some(std::path::PathBuf::from(d)),
            None => self
                .home()
                .filter(|h| h.starts_with('/'))
                .map(|h| std::path::Path::new(h).join(".local").join("bin")),
        }
    }

    /// The folders of this environment's `PATH`, in order: an empty entry is the current folder (`.`), as a shell reads
    /// it. None when `PATH` is not set.
    pub fn path_dirs(&self) -> Option<Vec<std::path::PathBuf>> {
        let path = self.get("PATH")?;
        Some(
            std::env::split_paths(path)
                .map(|d| {
                    if d.as_os_str().is_empty() {
                        std::path::PathBuf::from(".")
                    } else {
                        d
                    }
                })
                .collect(),
        )
    }

    /// The first file NAME in the folders of this environment's `PATH` that has an execute bit, as the path to run (the
    /// lookup `execvp` makes, on this environment's own `PATH`, not the process's). None when `PATH` is not set or no
    /// folder has it. The check is eitri's (stig already depends on it for `os-release`): a file that is not a plain file
    /// (a folder, a missing link) is skipped, and so is one with no execute bit; whether this user may run it is the
    /// start's own answer (`EACCES`).
    pub fn find_program(&self, b: &saman::Blocking, name: &str) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        self.path_dirs()?
            .into_iter()
            .map(|d| d.join(name))
            .find(|p| {
                eitri::fs::metadata(b, p)
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    }

    /// Whether DIR is one of the folders of this environment's `PATH`.
    pub fn on_path(&self, dir: &std::path::Path) -> bool {
        self.get("PATH")
            .is_some_and(|p| std::env::split_paths(p).any(|d| d == dir))
    }

    /// What a child that talks to the user's systemd (`systemctl --user`, rootless podman) needs and this environment
    /// lacks: systemd's runtime folder `/run/user/UID` as `XDG_RUNTIME_DIR`, and its bus as `DBUS_SESSION_BUS_ADDRESS`,
    /// each only where EXISTS finds it. A login without a PAM session (Tailscale's SSH) gives neither. What is set stays.
    pub fn user_session(
        &self,
        exists: impl Fn(&std::path::Path) -> bool,
    ) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        let rt = match self.xdg(Xdg::Runtime) {
            Some(rt) => rt.to_string(),
            None => {
                let rt = format!("/run/user/{}", self.uid);
                if !exists(std::path::Path::new(&rt)) {
                    return out;
                }
                out.push((Xdg::Runtime.var(), rt.clone()));
                rt
            }
        };
        let bus = std::path::Path::new(&rt).join("bus");
        if self.get("DBUS_SESSION_BUS_ADDRESS").is_none() && exists(&bus) {
            out.push((
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", bus.display()),
            ));
        }
        out
    }
}
