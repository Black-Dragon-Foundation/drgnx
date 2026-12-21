//! The limits and the image allow-list of container jobs (Task 11b), read from the decoded runtime settings:
//! `agents-container-images` (`mod.rs` decodes it) and `agents-job-memory`; and what a granted network's proxy reaches:
//! `agents-net-hosts` and `sandbox-proxy-pinned-addresses`. A container job has no CPU cap: it shares the CPU by its
//! weight, as a runner's job does (M7 of the 2026-12-21 utilization audit).

use super::RuntimeValues;
use sleipnir::linux::podman::{Caps, PIDS};

/// The caps of a container job under VALUES.  The proxy network is the runner's to name.
pub fn caps(values: &RuntimeValues) -> Caps {
    Caps {
        images: values.agents_container_images.clone(),
        memory: values.agents_job_memory.clone(),
        cpus: None,
        pids: PIDS,
        proxy: None,
        net_hosts: values.agents_net_hosts.clone(),
        pins: values.sandbox_proxy_pins.clone(),
    }
}
