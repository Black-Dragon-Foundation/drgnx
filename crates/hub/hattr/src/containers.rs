//! The limits and the image allow-list of container jobs (Task 11b), read from the decoded runtime settings:
//! `agents-container-images` (`mod.rs` decodes it), `agents-job-memory` and `agents-job-cpus`; and what a granted
//! network's proxy reaches: `agents-net-hosts` and `sandbox-proxy-pinned-addresses`.

use super::RuntimeValues;
use sleipnir::linux::podman::{Caps, PIDS};

/// The caps of a container job under VALUES.  The proxy network is the runner's to name.
pub fn caps(values: &RuntimeValues) -> Caps {
    Caps {
        images: values.agents_container_images.clone(),
        memory: values.agents_job_memory.clone(),
        cpus: Some(values.agents_job_cpus),
        pids: PIDS,
        proxy: None,
        net_hosts: values.agents_net_hosts.clone(),
        pins: values.sandbox_proxy_pins.clone(),
    }
}
