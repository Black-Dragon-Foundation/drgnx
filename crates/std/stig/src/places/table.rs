//! The per-system fallback table: the answer for a place when no probe gave one.

use std::path::PathBuf;

use super::{Place, System};
use crate::{Env, Xdg};

/// What a fallback folder is relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    /// An absolute path.
    Root,
    /// The user's home.
    Home,
    /// `XDG_DATA_HOME`, else `~/.local/share`.
    Data,
    /// `XDG_CONFIG_HOME`, else `~/.config`.
    Config,
}

/// One fallback folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub base: Base,
    pub rel: &'static str,
}

const fn root(rel: &'static str) -> Entry {
    Entry {
        base: Base::Root,
        rel,
    }
}

const fn home(rel: &'static str) -> Entry {
    Entry {
        base: Base::Home,
        rel,
    }
}

const fn data(rel: &'static str) -> Entry {
    Entry {
        base: Base::Data,
        rel,
    }
}

impl Entry {
    /// The folder in ENV; None when its base is unknown (no absolute `HOME`).
    pub fn resolve(&self, env: &Env) -> Option<PathBuf> {
        let home = || env.home().filter(|h| h.starts_with('/')).map(PathBuf::from);
        match self.base {
            Base::Root => Some(PathBuf::from(self.rel)),
            Base::Home => home().map(|h| h.join(self.rel)),
            Base::Data => env
                .xdg(Xdg::Data)
                .map(PathBuf::from)
                .or_else(|| home().map(|h| h.join(".local/share")))
                .map(|d| d.join(self.rel)),
            Base::Config => env
                .xdg(Xdg::Config)
                .map(PathBuf::from)
                .or_else(|| home().map(|h| h.join(".config")))
                .map(|d| d.join(self.rel)),
        }
    }
}

/// The fallback folders of PLACE on SYSTEM, most wanted first.
pub fn fallback(system: System, place: Place) -> Vec<Entry> {
    let mac = system.is_macos();
    let arm = system == System::MacosArm;
    let debian_like = matches!(system, System::Debian | System::Ubuntu);
    let mut v: Vec<Entry> = Vec::new();
    match place {
        Place::ManDir => {
            v.push(root("/usr/local/share/man"));
            v.push(root("/usr/share/man"));
            if arm {
                v.push(root("/opt/homebrew/share/man"));
            }
        }
        Place::ZshFunctions => {
            if mac {
                v.push(root(if arm {
                    "/opt/homebrew/share/zsh/site-functions"
                } else {
                    "/usr/local/share/zsh/site-functions"
                }));
            } else if debian_like {
                v.push(root("/usr/share/zsh/vendor-completions"));
                v.push(root("/usr/local/share/zsh/site-functions"));
            } else {
                v.push(root("/usr/share/zsh/site-functions"));
                v.push(root("/usr/local/share/zsh/site-functions"));
            }
        }
        Place::BashCompletions => {
            if mac {
                v.push(root(if arm {
                    "/opt/homebrew/etc/bash_completion.d"
                } else {
                    "/usr/local/etc/bash_completion.d"
                }));
            } else {
                v.push(root("/usr/share/bash-completion/completions"));
            }
            v.push(data("bash-completion/completions"));
        }
        Place::FishCompletions => {
            if mac {
                v.push(root(if arm {
                    "/opt/homebrew/share/fish/vendor_completions.d"
                } else {
                    "/usr/local/share/fish/vendor_completions.d"
                }));
            } else {
                v.push(root("/usr/share/fish/vendor_completions.d"));
            }
            v.push(data("fish/vendor_completions.d"));
        }
        Place::ShellRc => {
            v.push(home(".zshrc"));
            v.push(home(if mac { ".bash_profile" } else { ".bashrc" }));
        }
        Place::SystemBin => {
            if system == System::Nixos {
                v.push(root("/run/current-system/sw/bin"));
                v.push(root("/run/wrappers/bin"));
                v.push(root("/nix/var/nix/profiles/default/bin"));
            }
            v.push(root("/usr/bin"));
            v.push(root("/bin"));
            v.push(root("/usr/local/bin"));
            if arm {
                v.push(root("/opt/homebrew/bin"));
            }
        }
        Place::Applications => {
            if mac {
                v.push(home("Applications"));
                v.push(root("/Applications"));
            } else {
                v.push(data("applications"));
                v.push(root("/usr/share/applications"));
            }
        }
        Place::Icons => {
            if !mac {
                v.push(data("icons/hicolor"));
                v.push(root("/usr/share/icons"));
            }
        }
        Place::JupyterKernels => {
            if mac {
                v.push(home("Library/Jupyter/kernels"));
            } else {
                v.push(data("jupyter/kernels"));
                v.push(root("/usr/share/jupyter/kernels"));
            }
            v.push(root("/usr/local/share/jupyter/kernels"));
        }
        Place::VulkanIcd => {
            if system == System::Nixos {
                v.push(root("/run/opengl-driver/share/vulkan/icd.d"));
            } else if mac {
                v.push(root(if arm {
                    "/opt/homebrew/share/vulkan/icd.d"
                } else {
                    "/usr/local/share/vulkan/icd.d"
                }));
            } else {
                v.push(root("/usr/share/vulkan/icd.d"));
                v.push(root("/etc/vulkan/icd.d"));
            }
        }
        Place::FontconfigCache => {
            v.push(home(".cache/fontconfig"));
            if !mac {
                v.push(root("/var/cache/fontconfig"));
            }
        }
        Place::BrowserBin => {
            if mac {
                v.push(root("/Applications"));
                v.push(home("Applications"));
            } else {
                v.push(root("/usr/bin"));
                v.push(root("/usr/local/bin"));
                v.push(root("/opt"));
                v.push(root("/snap/bin"));
            }
        }
    }
    v
}
