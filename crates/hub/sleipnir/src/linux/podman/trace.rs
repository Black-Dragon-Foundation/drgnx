//! A traced job (recorded keys, docs/develop/sleipnir.md, "The recorder"): what the podman argv adds so that the stage's
//! command runs behind the njosn shim, and the mount table that the reducer reads a path against.

use std::ffi::OsString;
use std::path::PathBuf;

use forseti::recorded::NoTraceReason;

use super::ContainerReq;

/// Where the shim appears in the container (read-only).
pub const SHIM_INSIDE: &str = "/run/drgnx/njosn";
/// Where the helper's socket appears in the container (read-only: `connect` needs no write on the file system).
pub const SOCK_INSIDE: &str = "/run/drgnx/njosn.sock";

/// The host files of a traced job: the shim binary, the helper's socket and the attempt's nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceMounts {
    pub shim: PathBuf,
    pub sock: PathBuf,
    pub nonce: u64,
}

/// `[SHIM_INSIDE, "record", "--nonce", N, "--", CMD...]`.
pub fn traced_argv(_nonce: u64, cmd: &[String]) -> Vec<String> {
    cmd.to_vec()
}

/// The job's mounts with their classes, from the same fields that the podman argv reads.
pub fn mount_table(_req: &ContainerReq) -> njosn::MountTable {
    njosn::MountTable::default()
}

/// Why REQ is never traced: a job with network or keys (its reads reach outside the container's files), or a runner
/// that cannot serve a listener (`access` false).
pub fn untraced_reason(_req: &ContainerReq, _access: bool) -> Option<NoTraceReason> {
    None
}

/// Whether the job's podman arguments hold what the recorder needs to be safe: every capability dropped, no new
/// privileges and a read-only root, and nothing that adds a capability or removes the confinement.
pub fn access_args_ok(_args: &[OsString]) -> bool {
    false
}
