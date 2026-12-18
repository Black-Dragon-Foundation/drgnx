//! A traced job (recorded keys, docs/develop/sleipnir.md, "The recorder"): what the podman argv adds so that the stage's
//! command runs behind the njosn shim, and the mount table that the reducer reads a path against.

use std::ffi::OsString;
use std::path::PathBuf;

use forseti::recorded::NoTraceReason;
use njosn::MountClass;

use super::{
    ART_INSIDE, ContainerReq, GATE_CACHE_INSIDE, GIT_DIR_INSIDE, OUT_INSIDE, UseMount, WORK,
};

/// Where the shim appears in the container (read-only).
pub const SHIM_INSIDE: &str = "/run/drgnx/njosn";
/// Where the helper's socket appears in the container (read-only: `connect` needs no write on the file system).
pub const SOCK_INSIDE: &str = "/run/drgnx/njosn.sock";

/// The SELinux type of a traced job's container. Both the container (`--security-opt label=type:`) and the helper's
/// socket (its `sockcreate` label) take it from here: with that type on the socket, `connect` from the container is
/// allowed (SELinux answered `EACCES` to the default `unconfined_service_t` socket, live run 2026-12-18).
pub const CONTAINER_TYPE: &str = "container_t";

/// The label for the helper's socket, `sockcreate` form: [`CONTAINER_TYPE`] at the lowest level.
pub fn socket_label() -> String {
    format!("system_u:system_r:{CONTAINER_TYPE}:s0")
}

/// The `--security-opt` value that gives the container [`CONTAINER_TYPE`].
pub fn label_arg() -> String {
    format!("label=type:{CONTAINER_TYPE}")
}

/// The host files of a traced job: the shim binary, the helper's socket and the attempt's nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceMounts {
    pub shim: PathBuf,
    pub sock: PathBuf,
    pub nonce: u64,
    /// The preset's folders at the top of the file system that its tool probes ([`forseti::recorded::TraceTables`]).
    pub probe_roots: Vec<String>,
}

/// `[SHIM_INSIDE, "record", "--nonce", N, "--", CMD...]`.
pub fn traced_argv(nonce: u64, cmd: &[String]) -> Vec<String> {
    let mut a = vec![
        SHIM_INSIDE.to_string(),
        "record".into(),
        "--nonce".into(),
        nonce.to_string(),
        "--".into(),
    ];
    a.extend(cmd.iter().cloned());
    a
}

/// The roots of the image: its files are fixed by the image's key, so a read of one is no input.
const IMAGE_ROOTS: [&str; 10] = [
    "/usr", "/lib", "/lib64", "/bin", "/sbin", "/etc", "/opt", "/var", "/root", "/home",
];

/// The writable tmpfs of a `--read-only` container, besides `/tmp` and `/dev/shm`: podman mounts one on `/run` and on
/// `/var/tmp`. What a unit writes there is data between units (audit F5).
const TMPFS_ROOTS: [&str; 2] = ["/run", "/var/tmp"];

/// The job's mounts with their classes, from the same fields that the podman argv reads. The longest mount decides.
pub fn mount_table(req: &ContainerReq) -> njosn::MountTable {
    let mut rows: Vec<(PathBuf, MountClass)> = vec![
        (WORK.into(), MountClass::Tree),
        (GIT_DIR_INSIDE.into(), MountClass::GitDir),
        (crate::gitro::GIT_OBJECTS_INSIDE.into(), MountClass::GitDir),
        ("/tmp".into(), MountClass::Scratch),
        ("/dev/shm".into(), MountClass::Scratch),
        ("/proc".into(), MountClass::Kernel),
        ("/sys".into(), MountClass::Kernel),
        ("/dev".into(), MountClass::Kernel),
        (ART_INSIDE.into(), MountClass::Artifact),
        (OUT_INSIDE.into(), MountClass::Artifact),
        (GATE_CACHE_INSIDE.into(), MountClass::Artifact),
    ];
    rows.extend(
        IMAGE_ROOTS
            .iter()
            .map(|r| (PathBuf::from(r), MountClass::Artifact)),
    );
    rows.extend(
        TMPFS_ROOTS
            .iter()
            .map(|r| (PathBuf::from(r), MountClass::Scratch)),
    );
    if let Some(m) = &req.runner {
        // the jobserver fifo: cargo and each rustc open it by path, and it holds no file content (audit B3)
        if m.jobserver.is_some() {
            rows.push((super::JOBSERVER_INSIDE.into(), MountClass::Kernel));
        }
        // the preset's tool looks for its config in every folder up to `/`: the stat of an absent file is no escape (R2)
        if let Some(t) = &m.trace {
            rows.extend(
                t.probe_roots
                    .iter()
                    .map(|r| (r.into(), MountClass::Artifact)),
            );
        }
        rows.extend(
            m.outputs
                .iter()
                .map(|o| (PathBuf::from(&o.inside), MountClass::Output)),
        );
        rows.extend(
            m.caches
                .iter()
                .map(|c| (PathBuf::from(&c.inside), MountClass::Artifact)),
        );
        for u in &m.uses {
            let at = match u {
                UseMount::Dir { name, .. } | UseMount::Image { name, .. } => {
                    format!("{ART_INSIDE}/{name}")
                }
                UseMount::At { at, .. } => format!("{WORK}/{at}"),
                UseMount::Cow { name, at, .. } => match at {
                    Some(at) => format!("{WORK}/{at}"),
                    None => format!("{ART_INSIDE}/{name}"),
                },
            };
            rows.push((at.into(), MountClass::Artifact));
        }
    }
    // an output folder under `/work` is the stage's own, not the tree: `MountTable::new` sorts the longest mount first
    njosn::MountTable::new(rows)
}

/// Why REQ is never traced: a job with network or keys (its reads reach outside the container's files), or a runner
/// that cannot serve a listener (`access` false).
pub fn untraced_reason(req: &ContainerReq, access: bool) -> Option<NoTraceReason> {
    if req.net || req.keys.is_some() {
        Some(NoTraceReason::NetOrKeys)
    } else if !access {
        Some(NoTraceReason::NoAccess)
    } else {
        None
    }
}

/// Whether the job's podman arguments hold what the recorder needs to be safe: every capability dropped, no new
/// privileges and a read-only root, and nothing that adds a capability or removes the confinement.
pub fn access_args_ok(args: &[OsString]) -> bool {
    let has = |w: &str| args.iter().any(|a| a == w);
    let adds = args.iter().any(|a| {
        let a = a.to_string_lossy();
        a.starts_with("--cap-add")
            || a.starts_with("--privileged")
            || a.starts_with("--security-opt=seccomp")
    });
    has("--cap-drop=all") && has("--security-opt=no-new-privileges") && has("--read-only") && !adds
}
