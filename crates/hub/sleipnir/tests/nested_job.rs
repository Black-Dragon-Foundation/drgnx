//! The rows of a runner job with the `nested-containers` feature (docs/guide/runners.md, "Containers inside a job"), and
//! of a job without it. Each row needs the job it names, so only its own stage of drgnx's pack runs it, never a nextest
//! stage (`.config/nextest.toml` leaves this binary out):
//!
//! ```text
//! cargo test -p sleipnir --features linux --test nested_job nested::   # the `fleet` stage (test/runners/fleet-stage.sh)
//! cargo test -p sleipnir --features linux --test nested_job plain::    # the `nested-plain` stage
//! ```
//!
//! `fleet-stage.sh` loads the `fleet-base` archive into the job's own podman and points that podman at the job's `/tmp`
//! (the root file system is read-only) before it runs the `nested::` rows.
#![cfg(target_os = "linux")]

use sleipnir::tool::Output;
use std::path::Path;
use std::time::Duration;

/// Every command of a row ends in this time, or the row fails: a hung nested podman is a fault, not a wait.
const LIMIT: Duration = Duration::from_secs(300);
/// The base image the `fleet-base` archive holds, as `podman load` names it.
const BASE: &str = "registry.fedoraproject.org/fedora:45";
const MIB: u64 = 1024 * 1024;

/// The variables that point the job's podman at its storage and its settings under `/tmp` (`fleet-stage.sh` sets them):
/// a tool's environment passes only a fixed list, so these go by name (r-fleet2, 2026-12-21: without them podman wrote
/// to `/var/lib/containers`, on the read-only root).
const PODMAN_VARS: [&str; 2] = ["CONTAINERS_STORAGE_CONF", "CONTAINERS_CONF"];

fn run(b: &saman::Blocking, program: &str, args: &[&str]) -> Output {
    let values: Vec<(&str, String)> = PODMAN_VARS
        .iter()
        .filter_map(|k| Some((*k, stig::var_os(k)?.into_string().ok()?)))
        .collect();
    let env: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
    sleipnir::tool::limited(b, Path::new(program), args, &env, LIMIT).expect("spawn")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The field NAME of this process's status file, `/proc/PID/status` (eitri never follows a link, and `/proc/self` is
/// one: the `nested-plain` proof of 2026-12-21 failed on it).
fn status(b: &saman::Blocking, name: &str) -> String {
    let at = format!("/proc/{}/status", std::process::id());
    let s = eitri::read_string(b, Path::new(&at), eitri::SMALL_FILE).unwrap();
    s.lines()
        .find_map(|l| l.strip_prefix(&format!("{name}:")))
        .unwrap_or_else(|| panic!("no {name} in /proc/self/status"))
        .trim()
        .to_string()
}

/// The job's own cgroup's `memory.current`: the job has a private cgroup namespace, so its cgroup is the root it sees.
fn memory_current(b: &saman::Blocking) -> u64 {
    eitri::read_string(
        b,
        Path::new("/sys/fs/cgroup/memory.current"),
        eitri::SMALL_FILE,
    )
    .unwrap()
    .trim()
    .parse()
    .unwrap()
}

mod nested {
    use super::*;

    /// Row 7: the job's podman runs the loaded base image with no network, offline.
    #[test]
    fn a_nested_container_runs_the_loaded_base_offline() {
        saman::entry(|b| {
            let o = run(
                b,
                "podman",
                &["run", "--rm", "--network=none", BASE, "echo", "nested-ok"],
            );
            assert!(o.status.success(), "{}", text(&o));
            assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "nested-ok");
        })
        .unwrap();
    }

    /// Row 8: what a nested container holds is the job's memory: 300 MiB in its `/dev/shm` raise the job's
    /// `memory.current` by about that much. The container says when it holds them on a FIFO (an event, not a wait).
    #[test]
    fn a_nested_containers_memory_is_the_jobs() {
        saman::entry(|b| {
            let dir = std::env::temp_dir().join("nested-mem");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let fifo = dir.join("held");
            let made = run(b, "mkfifo", &[fifo.to_str().unwrap()]);
            assert!(made.status.success(), "{}", text(&made));
            let before = memory_current(b);
            let vol = format!("{}:/held", fifo.display());
            let o = run(
                b,
                "podman",
                &[
                    "run",
                    "-d",
                    "--name",
                    "nested-mem",
                    "--network=none",
                    "--shm-size=400m",
                    "-v",
                    &vol,
                    BASE,
                    "sh",
                    "-c",
                    "head -c 300M /dev/zero > /dev/shm/x && echo held > /held && exec sleep 600",
                ],
            );
            assert!(o.status.success(), "{}", text(&o));
            // (eitri reads regular files only: `cat` opens the FIFO and ends when the container closes it)
            let held = run(b, "cat", &[fifo.to_str().unwrap()]);
            let after = memory_current(b);
            let gone = run(b, "podman", &["rm", "-f", "nested-mem"]);
            assert_eq!(
                String::from_utf8_lossy(&held.stdout).trim(),
                "held",
                "{}",
                text(&held)
            );
            assert!(gone.status.success(), "{}", text(&gone));
            assert!(
                after >= before + 290 * MIB,
                "the job's memory.current went from {before} to {after}: the nested container's 300 MiB are not the job's"
            );
        })
        .unwrap();
    }

    /// Row 9: a nested container cannot write the job's tree (the runner mounted it read-only, and a less privileged
    /// namespace cannot make a locked mount writable), and it reaches no address outside the job.
    #[test]
    fn a_nested_container_writes_no_tree_and_reaches_no_network() {
        saman::entry(|b| {
            let tree = std::env::current_dir().unwrap();
            let vol = format!("{}:/t", tree.display());
            let w = run(
                b,
                "podman",
                &[
                    "run",
                    "--rm",
                    "--network=none",
                    "-v",
                    &vol,
                    BASE,
                    "touch",
                    "/t/nested-write",
                ],
            );
            assert!(
                !w.status.success(),
                "a nested container wrote the tree: {}",
                text(&w)
            );
            assert!(!eitri::fs::present(b, tree.join("nested-write")));
            // the inner bridge has no uplink: a connect fails (refused, unreachable or its bound)
            let n = run(
                b,
                "podman",
                &[
                    "run",
                    "--rm",
                    BASE,
                    "timeout",
                    "20",
                    "bash",
                    "-c",
                    "exec 3<>/dev/tcp/1.1.1.1/443",
                ],
            );
            assert!(
                !n.status.success(),
                "a nested container reached the network: {}",
                text(&n)
            );
        })
        .unwrap();
    }
}

mod plain {
    use super::*;

    /// Row 10: a job without the feature gained nothing. Its bounding set is empty and `no_new_privs` is on, so no
    /// setuid helper can map many ids: a user namespace with a range of ids is refused. (A plain job may still make a
    /// one-id user namespace and mount a tmpfs in it, as any unprivileged process may; spike S1.)
    #[test]
    fn a_job_without_the_feature_gained_nothing() {
        saman::entry(|b| {
            assert_eq!(status(b, "CapBnd"), "0000000000000000");
            assert_eq!(status(b, "CapEff"), "0000000000000000");
            assert_eq!(status(b, "NoNewPrivs"), "1");
            let o = run(
                b,
                "unshare",
                &[
                    "--user",
                    "--map-users=1:1:100",
                    "--map-groups=1:1:100",
                    "true",
                ],
            );
            assert!(
                !o.status.success(),
                "a plain job mapped many ids: {}",
                text(&o)
            );
            // refused by the map's helper, not by a word unshare did not know
            assert!(text(&o).contains("newuidmap"), "{}", text(&o));
        })
        .unwrap();
    }
}
