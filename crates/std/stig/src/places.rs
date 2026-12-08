//! Places: where the system expects a file that the editor or the hub puts there (the places standard,
//! docs/develop/standards/places.md). A place is a kind and a path, never an rc-line format, so a Windows backend can
//! come later (v1 builds none).
//!
//! The system is asked first ([`PROBES`]: `manpath`, the user's zsh `fpath`, `pkg-config`, fish's data dirs; run by
//! `draugr::places`, which `stig` cannot depend on). A per-system table ([`fallback`]) answers only where a probe has
//! no answer. The one `/etc/os-release` parser is here too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod os_release;
mod table;

pub use os_release::{OsRelease, os_release, os_release_from, os_release_in, system, system_for};
pub use table::{Base, Entry, fallback};

use crate::Env;

/// A kind of place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Place {
    /// The folders `man` searches.
    ManDir,
    /// Folders on the user's zsh `fpath` where a completion file goes.
    ZshFunctions,
    /// Folders where bash-completion reads completion files.
    BashCompletions,
    /// Folders where fish reads vendor completion files.
    FishCompletions,
    /// The user's shell start file (see [`Places::user_rc`]).
    ShellRc,
    /// The folders that hold the system's programs.
    SystemBin,
    /// Desktop entries (`.desktop` files; macOS: the applications folder).
    Applications,
    /// The icon theme folder.
    Icons,
    /// Jupyter kernel specs.
    JupyterKernels,
    /// Vulkan ICD manifests.
    VulkanIcd,
    /// The fontconfig cache.
    FontconfigCache,
    /// Folders that hold a browser's program.
    BrowserBin,
}

impl Place {
    /// Every kind of place.
    pub const ALL: [Place; 12] = [
        Place::ManDir,
        Place::ZshFunctions,
        Place::BashCompletions,
        Place::FishCompletions,
        Place::ShellRc,
        Place::SystemBin,
        Place::Applications,
        Place::Icons,
        Place::JupyterKernels,
        Place::VulkanIcd,
        Place::FontconfigCache,
        Place::BrowserBin,
    ];
}

/// The system the editor runs on, as far as the places differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum System {
    Fedora,
    Opensuse,
    Debian,
    Ubuntu,
    Arch,
    Nixos,
    OtherLinux,
    MacosArm,
    MacosIntel,
}

impl System {
    pub fn is_macos(self) -> bool {
        matches!(self, System::MacosArm | System::MacosIntel)
    }

    /// Every system of the v1 targets.
    pub const ALL: [System; 9] = [
        System::Fedora,
        System::Opensuse,
        System::Debian,
        System::Ubuntu,
        System::Arch,
        System::Nixos,
        System::OtherLinux,
        System::MacosArm,
        System::MacosIntel,
    ];
}

/// One question to the system: run PROGRAM with ARGS, and the stdout answers PLACE.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    pub place: Place,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

/// The probes, in the order they run.
pub const PROBES: &[Probe] = &[
    Probe {
        place: Place::ManDir,
        program: "manpath",
        args: &[],
    },
    Probe {
        place: Place::ZshFunctions,
        program: "zsh",
        args: &["-ic", "print -l $fpath"],
    },
    Probe {
        place: Place::BashCompletions,
        program: "pkg-config",
        args: &["--variable=completionsdir", "bash-completion"],
    },
    Probe {
        place: Place::FishCompletions,
        program: "fish",
        args: &["-c", "printf %s\\n $__fish_vendor_completionsdirs"],
    },
];

/// The folders that a probe's STDOUT names for PLACE. A line or a colon-separated item that is not an absolute path is
/// dropped; for zsh, only the folders that hold completion files (`site-functions`, `vendor-completions`).
pub fn parse_probe(place: Place, stdout: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for item in stdout.lines().flat_map(|l| l.split(':')) {
        let item = item.trim();
        if !item.starts_with('/') {
            continue;
        }
        let path = PathBuf::from(item);
        if place == Place::ZshFunctions {
            let holds_completions = path
                .file_name()
                .is_some_and(|n| n == "site-functions" || n == "vendor-completions");
            if !holds_completions {
                continue;
            }
        }
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// The places of one machine: a probe's answer where it gave one, else the system's fallback.
#[derive(Debug, Clone)]
pub struct Places {
    system: System,
    home: Option<PathBuf>,
    by_place: BTreeMap<Place, Vec<PathBuf>>,
}

impl Places {
    /// The places from the probes' ANSWERS (`None`: the program is missing or failed), for SYSTEM, in ENV.
    pub fn resolve(answers: &[(Place, Option<String>)], system: System, env: &Env) -> Places {
        let by_place = Place::ALL
            .into_iter()
            .map(|place| {
                let probed = answers
                    .iter()
                    .find(|(p, _)| *p == place)
                    .and_then(|(_, text)| text.as_deref())
                    .map(|text| parse_probe(place, text))
                    .unwrap_or_default();
                let paths = if probed.is_empty() {
                    fallback(system, place)
                        .iter()
                        .filter_map(|e| e.resolve(env))
                        .collect()
                } else {
                    probed
                };
                (place, paths)
            })
            .collect();
        Places {
            system,
            home: env.home().filter(|h| h.starts_with('/')).map(PathBuf::from),
            by_place,
        }
    }

    pub fn system(&self) -> System {
        self.system
    }

    /// The folders of PLACE, most wanted first.
    pub fn get(&self, place: Place) -> &[PathBuf] {
        self.by_place.get(&place).map_or(&[], Vec::as_slice)
    }

    /// The start file of the user's shell SHELL_NAME (`zsh`, `bash`, `fish`) that a PATH or `fpath` line goes in:
    /// zsh's is under ZDOTDIR when it is set; fish needs none (None).
    pub fn user_rc(&self, shell_name: &str, zdotdir: Option<&Path>) -> Option<PathBuf> {
        let home = self.home.as_deref()?;
        match shell_name {
            "zsh" => Some(zdotdir.unwrap_or(home).join(".zshrc")),
            "bash" if self.system.is_macos() => Some(home.join(".bash_profile")),
            "bash" => Some(home.join(".bashrc")),
            _ => None,
        }
    }
}
