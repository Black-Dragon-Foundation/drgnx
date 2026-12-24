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

    /// One line of `/proc/PID/mountinfo`: the device, the folder of it that is mounted, the mount point, and the file
    /// system's type, source and options after the `-`.
    #[derive(Debug)]
    struct Mounted {
        dev: String,
        root: String,
        at: String,
        fs: String,
    }

    /// Each mount this process sees.
    fn mounts(b: &saman::Blocking) -> Vec<Mounted> {
        let at = format!("/proc/{}/mountinfo", std::process::id());
        eitri::read_string(b, Path::new(&at), eitri::SMALL_FILE)
            .unwrap()
            .lines()
            .filter_map(|l| {
                let (head, tail) = l.split_once(" - ")?;
                let mut f = head.split(' ').skip(2);
                Some(Mounted {
                    dev: f.next()?.into(),
                    root: f.next()?.into(),
                    at: f.next()?.into(),
                    fs: tail.into(),
                })
            })
            .collect()
    }

    /// Whether the mount M of ALL is the job's to write, or podman's own part of the container. Every other mount is one
    /// that no job may write: a new kind of mount is looked at until it is named here. The option `ro` does not decide,
    /// because podman's mount of an image does not have it.
    fn jobs_own(m: &Mounted, all: &[Mounted]) -> bool {
        let (at, fs) = (m.at.as_str(), m.fs.as_str());
        let under = |root: &str| Path::new(at).starts_with(root);
        // the tree without the mounts in it, and an artifact that the job has as a layer of its own
        let layer = (at == "/work" || under("/art")) && fs.contains("upperdir=");
        let given = [
            "/tmp",
            "/cache",
            "/outputs",
            "/out",
            "/jobserver",
            "/drgnx-stats",
        ]
        .into_iter()
        .any(under);
        // the root, the kernel's file systems, the memory folders of a read-only container, the files podman writes
        let containers = ["/proc", "/sys", "/dev"].into_iter().any(under)
            || [
                "/",
                "/run",
                "/var/tmp",
                "/run/.containerenv",
                "/etc/hosts",
                "/etc/hostname",
                "/etc/resolv.conf",
            ]
            .contains(&at);
        // two folders are the container's own by what they are, never by their name: podman's copy of the machine's
        // `mounts.conf` folders, in this container's own folder on a memory file system, and the folder of the network
        // namespaces that the job's own podman makes in the job's own `/run`
        let memory = fs.starts_with("tmpfs ");
        let secrets = at == "/run/secrets"
            && memory
            && m.root.contains("/overlay-containers/")
            && m.root.ends_with("/userdata/run/secrets");
        let netns = at == "/run/netns"
            && memory
            && all
                .iter()
                .any(|r| r.at == "/run" && r.root == "/" && r.dev == m.dev);
        layer || given || containers || secrets || netns
    }

    /// Row 9a: a nested container that writes the tree writes the job's own layer. The job's `/work` is that layer, over
    /// the read-only slot, so the write is the job's and goes with it. (That no write of a layer reaches the source is
    /// `runner_host`'s `fleet_a_stage_writes_its_tree_in_its_own_layer`: a job sees no path of its slot.)
    #[test]
    fn a_nested_containers_write_in_the_tree_is_in_the_jobs_layer() {
        saman::entry(|b| {
            let work = mounts(b)
                .into_iter()
                .find(|m| m.at == "/work")
                .expect("the job's tree is a mount");
            assert!(
                work.fs.starts_with("overlay ") && work.fs.contains("upperdir="),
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
    /// partition of a cache: other jobs read the same folders) stays read-only, also for a remount: of the job itself, and
    /// of a nested container that has SYS_ADMIN. The row asks the kernel whether a write is allowed (`test -w`, which
    /// says no on a read-only mount and on a read-only file system) and writes nothing, so a runner that fails it keeps
    /// its artifacts whole; the job's own try is in a mount namespace of its own. The writes themselves are
    /// [`no_write_passes_a_read_only_view`] and `runner_host`'s `fleet_a_nested_job_writes_no_read_only_folder`.
    #[test]
    fn a_read_only_mount_of_the_job_stays_read_only() {
        saman::entry(|b| {
            let all = mounts(b);
            let looked: Vec<&Mounted> = all.iter().filter(|m| !jobs_own(m, &all)).collect();
            let read_only: Vec<&str> = looked.iter().map(|m| m.at.as_str()).collect();
            for at in [
                "/art/fleet-base",
                "/art/fleet-runner-image",
                "/work/.git",
                sleipnir::gitro::GIT_OBJECTS_INSIDE,
            ] {
                assert!(
                    read_only.iter().any(|m| m.starts_with(at)),
                    "no read-only mount at {at}: {read_only:?}"
                );
            }
            let remount = |at: &str| {
                format!(
                    "command -v mount > /dev/null && [ -e {at} ] && echo tried; mount -o remount,rw {at}; \
                     mount -o remount,bind,rw {at}; if [ -w {at} ]; then echo writable; fi"
                )
            };
            let writable = |said: &str| {
                assert!(
                    said.lines().any(|l| l == "tried"),
                    "no `mount` here, or nothing at the mount point: {said}"
                );
                said.lines().any(|l| l == "writable")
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
                "read-only mounts of the job became writable:\n{}\nthe row looked at: {looked:#?}\nof the mounts in /run: {:#?}",
                open.join("\n"),
                all.iter()
                    .filter(|m| m.at.starts_with("/run"))
                    .collect::<Vec<_>>()
            );
        })
        .unwrap();
    }

    /// Row 9b with real writes, on two folders that the row makes: one behind a read-only view, mounted with the runner's
    /// own option, and one behind a read-only bind. The job itself and a nested container with SYS_ADMIN try every way of
    /// `write-read-only.sh`. The bind's folder changes, so the tries are good ones; the view's folder does not.
    #[test]
    fn no_write_passes_a_read_only_view() {
        use sleipnir::linux::ownmount::{OwnMount, options, point};
        const TRY: &str = include_str!("../data/write-read-only.sh");
        saman::entry(|b| {
            for (who, nested) in [("job", false), ("container", true)] {
                let dir = std::env::temp_dir().join(format!("view-row-{who}"));
                let shared = |kind: &str| {
                    let d = dir.join(kind);
                    eitri::fs::create_dir_all(b, &d).unwrap();
                    eitri::fs::write(b, d.join("f"), b"whole").unwrap();
                    d
                };
                let (viewed, bound) = (shared("viewed"), shared("bound"));
                let m = OwnMount {
                    lowers: vec![viewed.clone()],
                    upper: None,
                    work: dir.join("ro/0"),
                    file: None,
                };
                let (view, bind) = (point(&m.work), dir.join("bind"));
                for d in [&m.work, &view, &bind] {
                    eitri::fs::create_dir_all(b, d).unwrap();
                }
                let (view, bind) = (view.to_str().unwrap(), bind.to_str().unwrap());
                let opts = options(&m, None).unwrap();
                for args in [
                    vec!["-t", "overlay", "overlay", "-o", &opts, view],
                    vec!["--bind", bound.to_str().unwrap(), bind],
                    vec!["-o", "remount,bind,ro", bind],
                ] {
                    let o = run(b, "mount", &args);
                    assert!(o.status.success(), "{args:?}: {}", text(&o));
                }
                let said = if nested {
                    let (v, w) = (format!("{view}:/v:ro"), format!("{bind}:/b:ro"));
                    let args = [
                        "--network=none",
                        "--cap-add=SYS_ADMIN",
                        "--security-opt=unmask=ALL",
                        "-v",
                        &v,
                        "-v",
                        &w,
                    ];
                    in_nested(b, &args, &format!("set -- /v /b\n{TRY}"))
                } else {
                    text(&run(
                        b,
                        "unshare",
                        &["--mount", "bash", "-c", TRY, "try", view, bind],
                    ))
                };
                for at in [view, bind] {
                    let o = run(b, "umount", &[at]);
                    assert!(o.status.success(), "{}", text(&o));
                }
                assert!(said.lines().any(|l| l == "ended"), "{who}: {said}");
                let now = |d: &Path| {
                    let f = eitri::read_string(b, &d.join("f"), eitri::SMALL_FILE).unwrap();
                    (f.trim().to_string(), eitri::fs::present(b, d.join("new")))
                };
                assert_eq!(now(&bound), ("bad".into(), true), "{who}, the bind: {said}");
                assert_eq!(now(&viewed), ("whole".into(), false), "{who}: {said}");
            }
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
