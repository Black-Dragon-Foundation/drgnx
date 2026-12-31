//! The agent profiles of the installed extensions' agent programs: made from the installed manifests at each read,
//! never kept and never a setting.

use hattr::profiles::{AcpV2, AgentProfile, ExtensionAgent};
use skald::Manifest;
use std::path::{Path, PathBuf};

/// The profile of the agent program of the extension with MANIFEST, when it has one. Its name is the extension's id.
pub(crate) fn profile_of(manifest: &Manifest) -> Option<AgentProfile> {
    let agent = manifest.agent.as_ref()?;
    Some(AgentProfile {
        name: manifest.pack.clone(),
        command: std::iter::once(agent.program.clone())
            .chain(agent.args.iter().cloned())
            .collect(),
        env: agent
            .env
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect(),
        mode: None,
        ai: None,
        model: None,
        tracker_tools: None,
        doc: Some(format!(
            "The agent program of the extension {}. It can only chat.",
            manifest.pack
        )),
        provider: None,
        job_safe: false,
        acp_v2: Some(if agent.acp == 2 {
            AcpV2::Auto
        } else {
            AcpV2::Off
        }),
        login: None,
        extension: Some(ExtensionAgent {
            id: manifest.pack.clone(),
            hosts: agent.hosts.clone(),
        }),
    })
}

/// The folder that the agent program of the extension ID has as its home; none for an ID that is not one folder.
fn home_of(data: &Path, id: &str) -> Option<PathBuf> {
    let one = !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    one.then(|| data.join(las::AGENT_HOMES).join(id))
}

/// Whether there is a folder of ID with something in it.
pub(crate) fn home_holds(b: &saman::Blocking, data: &Path, id: &str) -> bool {
    home_of(data, id).is_some_and(|home| {
        eitri::fs::symlink_metadata(b, &home).is_ok_and(|m| m.is_dir())
            && eitri::fs::read_dir(b, &home).is_ok_and(|mut entries| entries.next().is_some())
    })
}

/// The folder of ID is deleted, and nothing else: a link in its place goes and what it names stays, and nothing is
/// done when the folder of all homes is a link.
pub(crate) fn delete_home(b: &saman::Blocking, data: &Path, id: &str) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let Some(home) = home_of(data, id) else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "not the name of one folder",
        ));
    };
    let homes = data.join(las::AGENT_HOMES);
    if eitri::fs::symlink_metadata(b, &homes).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "the folder of the homes is a link",
        ));
    }
    match eitri::fs::symlink_metadata(b, &home) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => eitri::fs::remove_dir_all(b, &home),
        Ok(_) => eitri::fs::remove_file(b, &home),
    }
}

#[cfg(test)]
mod tests;
