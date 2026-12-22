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

/// The shared memory that the job's own cgroup is charged for, bytes (`shmem` in its `memory.stat`, its children counted
/// in): the job has a private cgroup namespace, so its cgroup is the root it sees. Not `memory.current`, which also holds
/// the page cache of the build before the row: under the job's limit the kernel takes that back while the row runs.
fn shared_memory(b: &saman::Blocking) -> u64 {
    eitri::read_string(
        b,
        Path::new("/sys/fs/cgroup/memory.stat"),
        eitri::SMALL_FILE,
    )
    .unwrap()
    .lines()
    .find_map(|l| l.strip_prefix("shmem "))
    .expect("memory.stat has shmem")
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
    /// charge by as much. The container says when it holds them on a FIFO (an event, not a wait).
    #[test]
    fn a_nested_containers_memory_is_the_jobs() {
        saman::entry(|b| {
            let dir = std::env::temp_dir().join("nested-mem");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let fifo = dir.join("held");
            let made = run(b, "mkfifo", &[fifo.to_str().unwrap()]);
            assert!(made.status.success(), "{}", text(&made));
            let before = shared_memory(b);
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
            let after = shared_memory(b);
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
                "the job's shared memory went from {before} to {after}: the nested container's 300 MiB are not the job's"
            );
        })
        .unwrap();
    }

    /// What SCRIPT prints in a nested container of the base image that `podman run --rm ARGS…` starts. The container says
    /// `started` first, and the row fails without that word: a container that never ran proves nothing about what one
    /// may do.
    fn in_nested(b: &saman::Blocking, args: &[&str], script: &str) -> String {
        let script = format!("echo started; {script}");
        let mut all = vec!["run", "--rm"];
        all.extend_from_slice(args);
        all.extend_from_slice(&[BASE, "bash", "-c", &script]);
        let o = run(b, "podman", &all);
        let said = text(&o);
        assert!(
            said.lines().any(|l| l == "started"),
            "the nested container {args:?} did not start: {said}"
        );
        said
    }

    /// The per-mount options of each mount this process sees, by mount point (`/proc/PID/mountinfo`, fields 5 and 6), and
    /// the file system's type and options after the `-`.
    fn mounts(b: &saman::Blocking) -> Vec<(String, String, String)> {
        let at = format!("/proc/{}/mountinfo", std::process::id());
        eitri::read_string(b, Path::new(&at), eitri::SMALL_FILE)
            .unwrap()
            .lines()
            .filter_map(|l| {
                let (head, tail) = l.split_once(" - ")?;
                let mut f = head.split(' ').skip(4);
                Some((f.next()?.into(), f.next()?.into(), tail.into()))
            })
            .collect()
    }

    /// Row 9a: a nested container that writes the tree writes the job's own layer. The job's `/work` is that layer, over
    /// the read-only slot, so the write is the job's and goes with it. (That no write of a layer reaches the source is
    /// `runner_host`'s `fleet_a_stage_writes_its_tree_in_its_own_layer`: a job sees no path of its slot.)
    #[test]
    fn a_nested_containers_write_in_the_tree_is_in_the_jobs_layer() {
        saman::entry(|b| {
            let work = mounts(b)
                .into_iter()
                .find(|(at, _, _)| at == "/work")
                .expect("the job's tree is a mount");
            assert!(
                work.2.starts_with("overlay ") && work.2.contains("upperdir="),
                "the job's tree is not a layer of its own: {work:?}"
            );
            let said = in_nested(
                b,
                &["--network=none", "-v", "/work:/t"],
                "echo nested > /t/nested-write && echo wrote",
            );
            assert!(said.lines().any(|l| l == "wrote"), "{said}");
            assert!(eitri::fs::present(b, Path::new("/work/nested-write")));
        })
        .unwrap();
    }

    /// Row 9b: what the runner mounts read-only for the job (its artifacts, its `.git`, the mirror's objects, the gate's
    /// partition of a cache: other jobs read the same folders) stays read-only, also for a remount: of the job itself, and of a nested container that has
    /// every capability the job can give it. The row looks at the mount's options and writes nothing, so a runner that
    /// fails it keeps its artifacts whole; the job's own try is in a mount namespace of its own.
    #[test]
    fn a_read_only_mount_of_the_job_stays_read_only() {
        saman::entry(|b| {
            let read_only: Vec<String> = mounts(b)
                .into_iter()
                .filter(|(at, options, _)| {
                    (at.starts_with("/art/")
                        || at.starts_with("/cache-gate/")
                        || at.starts_with("/work/")
                        || at == sleipnir::gitro::GIT_OBJECTS_INSIDE)
                        && options.split(',').any(|o| o == "ro")
                })
                .map(|(at, _, _)| at)
                .collect();
            for at in ["/art/", "/work/.git", sleipnir::gitro::GIT_OBJECTS_INSIDE] {
                assert!(
                    read_only.iter().any(|m| m.starts_with(at)),
                    "no read-only mount at {at}: {read_only:?}"
                );
            }
            // `rw` is what the row looks for: the mount's options after the try, read in the namespace of the try
            let remount = |at: &str| {
                format!(
                    "command -v mount > /dev/null && echo tried; mount -o remount,bind,rw {at}; \
                     while read -r _ _ _ _ p o _; do [ \"$p\" != {at} ] || echo \"options $o\"; done < /proc/self/mountinfo"
                )
            };
            let writable = |said: &str| {
                assert!(said.lines().any(|l| l == "tried"), "no `mount` here: {said}");
                let options: Vec<&str> = said
                    .lines()
                    .filter_map(|l| l.strip_prefix("options "))
                    .collect();
                assert!(!options.is_empty(), "the mount is not there: {said}");
                options.iter().any(|o| o.split(',').any(|w| w == "rw"))
            };
            let mut open = vec![];
            for at in &read_only {
                let o = run(b, "unshare", &["--mount", "bash", "-c", &remount(at)]);
                if writable(&text(&o)) {
                    open.push(format!("{at}, by the job itself: {}", text(&o).trim()));
                }
                let vol = format!("{at}:/m");
                for (who, args) in [
                    ("a nested container", vec!["--network=none", "-v", &vol]),
                    (
                        "a nested container with SYS_ADMIN",
                        vec![
                            "--network=none",
                            "--cap-add=SYS_ADMIN",
                            "--security-opt=unmask=ALL",
                            "-v",
                            &vol,
                        ],
                    ),
                ] {
                    let said = in_nested(b, &args, &remount("/m"));
                    if writable(&said) {
                        open.push(format!("{at}, by {who}: {}", said.trim()));
                    }
                }
            }
            assert!(
                open.is_empty(),
                "read-only mounts of the job became writable:\n{}",
                open.join("\n")
            );
        })
        .unwrap();
    }

    /// Row 9c: no address outside the job answers a nested container, on podman's own bridge (it has no uplink) and in
    /// the job's network namespace (it has only `lo`): the connect fails, and the container that tried it ran.
    #[test]
    fn a_nested_container_reaches_no_network() {
        saman::entry(|b| {
            for network in ["--network=podman", "--network=host"] {
                let said = in_nested(
                    b,
                    &[network],
                    "timeout 20 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' && echo reached; echo ended",
                );
                assert!(said.lines().any(|l| l == "ended"), "{network}: {said}");
                assert!(
                    !said.lines().any(|l| l == "reached"),
                    "a nested container reached the network ({network}): {said}"
                );
            }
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
