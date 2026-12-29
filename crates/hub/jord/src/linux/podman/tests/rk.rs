//! Recorded keys (phase 1, Task 9): a traced job's argv and mount table, and when a job is never traced.

use super::*;
use crate::linux::podman::trace::{self, SHIM_INSIDE, SOCK_INSIDE, TraceMounts};
use forseti::recorded::NoTraceReason;
use njosn::MountClass;

fn mounts() -> TraceMounts {
    TraceMounts {
        shim: "/r/bin/0.1.0/drgnx-njosn".into(),
        sock: "/r/jobs/x1a.1/njosn.sock".into(),
        nonce: 7,
        probe_roots: vec!["/.cargo".into()],
    }
}

fn traced_req(argv: &[&str]) -> ContainerReq {
    ContainerReq {
        worktree: "/r/slots/k1".into(),
        runner: Some(RunnerMounts {
            writes_tree: false,
            // a read-only git needs the attempt's own layer for its `.git` mountpoint
            overlay: Some(crate::linux::overlay::Overlay {
                upper: "/r/jobs/x1a.1/tree.upper".into(),
                work: "/r/jobs/x1a.1/tree.work".into(),
                below: vec![],
            }),
            outputs: vec![OutputMount {
                layer: None,
                host: "/r/slots/k1-target".into(),
                inside: "/outputs/target".into(),
            }],
            caches: vec![CacheMount {
                host: "/r/cache/p/public/cargo".into(),
                inside: "/cache/cargo".into(),
                gate_ro: None,
            }],
            git_ro: Some(crate::gitro::GitRo {
                dir: "/r/git/k1".into(),
                objects: "/r/mirror/objects".into(),
            }),
            jobserver: None,
            trace: Some(mounts()),
            uses: vec![UseMount::Dir {
                host: "/r/art/tc".into(),
                name: "tc".into(),
            }],
            out: None,
            env: vec![],
        }),
        ..req(argv)
    }
}

/// [D] A traced job mounts the shim and the helper's socket read-only, and its command runs behind the shim; an untraced
/// job has neither.
#[test]
fn a_traced_job_has_the_shim_and_socket_mounts_read_only() {
    let a = on_runner(&traced_req(&["cargo", "build"]), &rcaps()).unwrap();
    assert!(
        a.contains(&format!("/r/bin/0.1.0/drgnx-njosn:{SHIM_INSIDE}:ro,z")),
        "{a:?}"
    );
    assert!(
        a.contains(&format!("/r/jobs/x1a.1/njosn.sock:{SOCK_INSIDE}:ro,z")),
        "{a:?}"
    );
    let image = a.iter().position(|s| s == "registry.example/tools@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef").unwrap();
    assert_eq!(
        a[image + 1..],
        [
            SHIM_INSIDE,
            "record",
            "--nonce",
            "7",
            "--",
            "cargo",
            "build"
        ]
    );
    let mut plain = traced_req(&["cargo", "build"]);
    plain.runner.as_mut().unwrap().trace = None;
    let p = on_runner(&plain, &rcaps()).unwrap();
    assert!(
        !p.iter()
            .any(|s| s.contains(SHIM_INSIDE) || s.contains(SOCK_INSIDE))
    );
    assert_eq!(p[p.len() - 2..], ["cargo", "build"]);
}

/// [D] Every mount has a class, and the longest mount decides.
#[test]
fn the_mount_table_classes_each_mount() {
    let t = trace::mount_table(&traced_req(&["cargo", "build"]));
    let class = |p: &str| t.class_of(std::path::Path::new(p)).map(|(c, _)| c);
    assert_eq!(class("/work/src/lib.rs"), Some(MountClass::Tree));
    assert_eq!(class("/work/.git/HEAD"), Some(MountClass::GitDir));
    assert_eq!(class("/gitobjects/ab/cd"), Some(MountClass::GitDir));
    assert_eq!(class("/outputs/target/debug/x"), Some(MountClass::Output));
    assert_eq!(class("/cache/cargo/registry"), Some(MountClass::Artifact));
    assert_eq!(class("/art/tc/bin/rustc"), Some(MountClass::Artifact));
    assert_eq!(class("/usr/lib/libc.so.6"), Some(MountClass::Artifact));
    assert_eq!(class("/tmp/x"), Some(MountClass::Scratch));
    assert_eq!(class("/dev/shm/x"), Some(MountClass::Scratch));
    assert_eq!(class("/proc/self/status"), Some(MountClass::Kernel));
    assert_eq!(class("/sys/devices"), Some(MountClass::Kernel));
    assert_eq!(class("/dev/null"), Some(MountClass::Kernel));
    assert_eq!(class("/nowhere/at/all"), None);
}

/// [D] B3: the jobserver fifo that a cargo job gets at `/jobserver` is no escape (cargo and each rustc open it by path);
/// R2: cargo looks for `.cargo/config.toml` in every parent folder up to `/`, and the stat of an absent one is no escape.
#[test]
fn the_jobserver_fifo_is_not_an_escape() {
    let mut req = traced_req(&["cargo", "build"]);
    let without = trace::mount_table(&req);
    assert_eq!(without.class_of(std::path::Path::new("/jobserver")), None);
    req.runner.as_mut().unwrap().jobserver = Some("/r/jobserver.fifo".into());
    let t = trace::mount_table(&req);
    let class = |p: &str| t.class_of(std::path::Path::new(p)).map(|(c, _)| c);
    assert_eq!(class("/jobserver"), Some(MountClass::Kernel));
    assert_eq!(class("/.cargo/config.toml"), Some(MountClass::Probe));
    // a neighbour of the fifo is still an escape
    assert_eq!(class("/jobserver2/x"), None);
}

/// F5 (a): `--read-only` still gives the container a writable tmpfs on `/run` and `/var/tmp`. What one unit writes there
/// and another reads is data between units, so they are scratch (a write log and a cross-unit check), like `/tmp`; the rest
/// of `/var`, `/etc` and the other image roots stay image files.
#[test]
fn writable_tmpfs_roots_are_scratch_not_artifact() {
    let req = traced_req(&["cargo", "build"]);
    let t = trace::mount_table(&req);
    let class = |p: &str| t.class_of(std::path::Path::new(p)).map(|(c, _)| c);
    assert_eq!(class("/var/tmp/x"), Some(MountClass::Scratch));
    assert_eq!(class("/run/x"), Some(MountClass::Scratch));
    assert_eq!(class("/var/lib/x"), Some(MountClass::Artifact));
    assert_eq!(class("/etc/hosts"), Some(MountClass::Artifact));
    assert_eq!(class("/tmp/x"), Some(MountClass::Scratch));
}

/// [D] Q2 B: a job with network or keys is never traced; a runner without access never traces.
#[test]
fn a_job_with_network_or_keys_is_never_traced() {
    let mut net = traced_req(&["x"]);
    net.net = true;
    assert_eq!(
        trace::untraced_reason(&net, true),
        Some(NoTraceReason::NetOrKeys)
    );
    let mut keyed = traced_req(&["x"]);
    keyed.keys = Some(KeyMounts {
        helper: "/r/bin/drgnx-key".into(),
        vars: vec![],
    });
    assert_eq!(
        trace::untraced_reason(&keyed, true),
        Some(NoTraceReason::NetOrKeys)
    );
    assert_eq!(trace::untraced_reason(&traced_req(&["x"]), true), None);
}

#[test]
fn no_access_gives_untraced_no_access() {
    assert_eq!(
        trace::untraced_reason(&traced_req(&["x"]), false),
        Some(NoTraceReason::NoAccess)
    );
    // the argv that the builder makes holds the three confinement flags: access is granted for it
    let mut plain = traced_req(&["x"]);
    plain.runner.as_mut().unwrap().trace = None;
    let args: Vec<std::ffi::OsString> = argv(
        &plain,
        &rcaps(),
        &RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice"),
    )
    .unwrap();
    assert!(trace::access_args_ok(&args));
    let mut weaker = args.clone();
    weaker.retain(|a| a != "--read-only");
    assert!(!trace::access_args_ok(&weaker));
    let mut more = args;
    more.push("--cap-add=SYS_PTRACE".into());
    assert!(!trace::access_args_ok(&more));
}

/// The container and the helper's socket take the SELinux type from one place: a traced job's argv has the type, and the
/// socket's label has the same type.
#[test]
fn a_traced_job_and_the_helper_socket_use_one_container_type() {
    let a = on_runner(&traced_req(&["cargo", "build"]), &rcaps()).unwrap();
    let i = a
        .iter()
        .position(|s| *s == format!("--security-opt={}", trace::label_arg()))
        .unwrap_or_else(|| panic!("no label option in {a:?}"));
    assert_eq!(a[i], "--security-opt=label=type:container_t");
    assert_eq!(trace::socket_label(), "system_u:system_r:container_t:s0");
    assert!(trace::socket_label().contains(trace::CONTAINER_TYPE));
    // an untraced job gets no label option
    let plain = on_runner(&req(&["cargo", "build"]), &rcaps()).unwrap();
    assert!(!plain.iter().any(|s| s.contains("label=type")), "{plain:?}");
}
