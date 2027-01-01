//! What the operating system decides for a sandbox's launch (`docs/develop/standards/platform.md`).

use gleipnir::Sandbox;
#[cfg(any(target_os = "macos", feature = "test-hooks"))]
use gleipnir::sbpl::MacContext;
use std::fs::File;

/// Where the kernel tells about the processes (a system without it has no such folder).
pub(crate) const PROC: &str = "/proc";

/// Makes DST share SRC's blocks; whether it did. Only Linux is asked: elsewhere the caller copies.
pub(crate) fn clone_file(_b: &saman::Blocking, dst: &File, src: &File) -> bool {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::ioctl_ficlone(dst, src).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _only_linux = (dst, src);
        false
    }
}

/// The macOS facts for the Seatbelt profile: the active developer dir behind xcode-select's root-owned link, by true
/// name (an Xcode under `/Applications` too, though draugr refuses its git), or none.
#[cfg(target_os = "macos")]
pub fn mac_context(b: &saman::Blocking) -> MacContext {
    let developer_dir = draugr::git::developer_dir(b)
        .ok()
        .and_then(|d| eitri::fs::canonicalize(b, d).ok());
    MacContext {
        developer_dir,
        ..Default::default()
    }
}

/// The facts that the Seatbelt profile needs, read on the FS class (they come from files); none on another system, where
/// only `sandbox run` (test-hooks) asks.
#[cfg(any(target_os = "macos", feature = "test-hooks"))]
pub(crate) async fn mac_facts() -> MacContext {
    #[cfg(target_os = "macos")]
    {
        saman::blocking::FS
            .run("dromi-mac-context", mac_context)
            .await
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        MacContext::default()
    }
}

/// SB with the facts of this system that it needs: a Mac's developer dir.
pub(crate) async fn with_facts(sb: Sandbox) -> Sandbox {
    #[cfg(target_os = "macos")]
    {
        sb.with_mac(mac_facts().await)
    }
    #[cfg(not(target_os = "macos"))]
    {
        sb
    }
}
