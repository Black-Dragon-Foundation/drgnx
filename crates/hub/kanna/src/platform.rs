//! What the operating system decides for the browser (`docs/develop/standards/platform.md`): the word the pins name a
//! system by, the cgroup tree, the host's announcements of its addresses, podman machine's ports and the browser host.

use crate::nevers::Changes;
use std::ffi::OsString;

/// The system as the pins name it.
pub(crate) const OS_WORD: &str = if cfg!(target_os = "macos") {
    "darwin"
} else {
    "linux"
};

/// Where the kernel keeps the cgroup tree.
pub(crate) const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Whether podman runs in a virtual machine whose control ports stand on the loopback of this system (a Mac).
pub(crate) const HAS_PODMAN_MACHINE: bool = cfg!(target_os = "macos");

/// The kernel's list of the IPv6 addresses of the interfaces (Linux).
#[cfg(test)]
pub(crate) const IF_INET6: &str = "/proc/net/if_inet6";

/// The ports of podman machine, read now; none where there is no such machine or it cannot be read.
pub(crate) async fn machine_ports_now() -> Option<Vec<u16>> {
    #[cfg(target_os = "macos")]
    {
        read_machine_ports().await.ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// `podman machine inspect` of the default machine and its config file (`<ConfigDir.Path>/<Name>.json`), read now.
#[cfg(target_os = "macos")]
async fn read_machine_ports() -> Result<Vec<u16>, String> {
    let out = crate::proc::Command::new("podman")
        .args(["machine", "inspect"])
        .stdin(std::process::Stdio::null())
        .output_async()
        .await
        .map_err(|e| format!("podman machine inspect: {e}"))?;
    let all: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("podman machine inspect: {e}"))?;
    let m = all.get(0).unwrap_or(&all);
    let file = m["ConfigDir"]["Path"]
        .as_str()
        .zip(m["Name"].as_str())
        .map(|(d, n)| std::path::Path::new(d).join(format!("{n}.json")));
    let config = match file {
        Some(file) => eitri::fs::read_async(file)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()),
        None => None,
    };
    crate::nevers::machine_ports(m, config.as_ref()).map_err(|e| e.to_string())
}

/// Not Linux: no announcements, the addresses are read on a schedule.
#[cfg(not(target_os = "linux"))]
pub(crate) fn address_changes(_b: &saman::Blocking, _tree: &saman::tree::Tree) -> Changes {
    None
}

/// A message for each change of the host's network (a link, an address or a route), from the kernel's route socket. The
/// one reader is the runner's (`jord::linux::netwatch`, one owner for both ends); its thread is an owner of TREE:
/// the stop wakes it by its descriptor and joins it. None when the socket or the eventfd cannot be made.
#[cfg(target_os = "linux")]
pub(crate) fn address_changes(_b2: &saman::Blocking, tree: &saman::tree::Tree) -> Changes {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let watch = jord::linux::netwatch::NetWatch::start("host-addrs", move |_b| {
        if tx.send(()).is_err() {
            tracing::debug!("the host-address watch has no reader left");
        }
    })?;
    tree.blocking(
        saman::tree::Spec::new("browser:host-addrs-thread", saman::tree::Kind::Thread),
        move |b| watch.stop(b),
    );
    Some(rx)
}

/// `ratatoskr browser-host`: its exit code. Not Linux: 1, as there is no browser host there.
pub(crate) fn host_main(b: &saman::Blocking, args: Vec<OsString>) -> i32 {
    #[cfg(target_os = "linux")]
    {
        crate::linux::host::main(b, args)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _only_when_used_elsewhere = (b, &args);
        annall::err_line("drgnx browser-host: the browser host is Linux only");
        1
    }
}
