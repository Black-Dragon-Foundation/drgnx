//! The one parser of `os-release`, and the system it names.

use std::path::Path;

use super::System;

/// The fields of `os-release` that the places read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
    pub version_id: Option<String>,
}

/// A value without its quotes (single or double).
fn unquote(v: &str) -> &str {
    let v = v.trim();
    for q in ['"', '\''] {
        if let Some(inner) = v.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner;
        }
    }
    v
}

/// The fields of the `os-release` TEXT.
pub fn os_release_from(text: &str) -> OsRelease {
    let mut out = OsRelease::default();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = unquote(value);
        match key.trim() {
            "ID" => out.id = value.to_owned(),
            "ID_LIKE" => out.id_like = value.split_whitespace().map(str::to_owned).collect(),
            "VERSION_ID" => out.version_id = Some(value.to_owned()),
            _ => {}
        }
    }
    out
}

/// The `os-release` under ROOT: `etc/os-release` (a link on most systems: it is followed), else `usr/lib/os-release`.
pub fn os_release_in(b: &saman::Blocking, root: &Path) -> villa::Result<OsRelease> {
    for rel in ["etc/os-release", "usr/lib/os-release"] {
        // the link is followed here, once; the file is then read by its real name, which holds no link
        let Ok(real) = eitri::fs::canonicalize(b, root.join(rel)) else {
            continue;
        };
        let text = eitri::read_string(b, &real, eitri::SMALL_FILE)?;
        return Ok(os_release_from(&text));
    }
    Err(villa::Error::not_found(
        "No os-release file is on this system.",
    ))
}

/// This machine's `os-release`.
pub fn os_release(b: &saman::Blocking) -> villa::Result<OsRelease> {
    os_release_in(b, Path::new("/"))
}

/// The system a single `os-release` word names.
fn known(word: &str) -> Option<System> {
    Some(match word {
        "fedora" | "rhel" | "centos" | "rocky" | "almalinux" => System::Fedora,
        "debian" => System::Debian,
        "ubuntu" => System::Ubuntu,
        "arch" | "manjaro" | "endeavouros" => System::Arch,
        "nixos" => System::Nixos,
        w if w.starts_with("opensuse") || w == "suse" || w == "sles" => System::Opensuse,
        _ => return None,
    })
}

/// The system that OS names on TARGET_OS (`std::env::consts::OS`) and ARCH (`std::env::consts::ARCH`).
pub fn system_for(target_os: &str, arch: &str, os: &OsRelease) -> System {
    if target_os == "macos" {
        return if arch == "aarch64" || arch == "arm64" {
            System::MacosArm
        } else {
            System::MacosIntel
        };
    }
    std::iter::once(os.id.as_str())
        .chain(os.id_like.iter().map(String::as_str))
        .find_map(known)
        .unwrap_or(System::OtherLinux)
}

/// This machine's system.
pub fn system(b: &saman::Blocking) -> System {
    let os = os_release(b).unwrap_or_default();
    system_for(std::env::consts::OS, std::env::consts::ARCH, &os)
}
