//! The agent profiles of the installed extensions' agent programs: made from the installed manifests at each read,
//! never kept and never a setting.

use hattr::profiles::{AcpV2, AgentProfile, ExtensionAgent};
use skald::Manifest;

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

#[cfg(test)]
mod tests;
