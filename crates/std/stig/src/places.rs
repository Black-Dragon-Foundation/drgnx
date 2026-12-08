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
pub fn parse_probe(_place: Place, _stdout: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// The places of one machine: a probe's answer where it gave one, else the system's fallback.
#[derive(Debug, Clone)]
pub struct Places {
    system: System,
    home: PathBuf,
    config: PathBuf,
    by_place: BTreeMap<Place, Vec<PathBuf>>,
}

impl Places {
    /// The places from the probes' ANSWERS (`None`: the program is missing or failed), for SYSTEM, in ENV.
    pub fn resolve(_answers: &[(Place, Option<String>)], system: System, _env: &Env) -> Places {
        Places {
            system,
            home: PathBuf::new(),
            config: PathBuf::new(),
            by_place: BTreeMap::new(),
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
    pub fn user_rc(&self, _shell_name: &str, _zdotdir: Option<&Path>) -> Option<PathBuf> {
        self.home.parent().and(self.config.parent()).and(None)
    }
}
