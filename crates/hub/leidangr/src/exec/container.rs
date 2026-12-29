//! Container jobs (Task 11b): the hub runs `podman run` from a fixed spec.
//!
//! The `podman run` line comes from the one builder shared with the runners, `jord::linux::podman::argv`
//! ([`argv`] here, with the hub's own placement): an agent's request carries an image *name* and a command; everything
//! else is fixed there or comes from settings ([`Caps`]): no capabilities, no new privileges, a read-only root with a
//! tmpfs `/tmp`, the worktree as the only mount, no network unless the matrix granted one, swap equal to memory, OOM
//! score 1000 and the container killed whole.  The command goes after the image, where podman stops reading options.
//! The image is the allow-list's reference pinned by digest; the hub pulls it ([`ensure_image`]), the job never does
//! (`--pull=never`).

use crate::shell_env::ShellEnv;
use gleipnir::{Refusal, Rule};
use jord::linux::podman;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

pub use jord::linux::podman::{
    CONTROLLERS, Caps, ContainerReq, JobNet, KeyMounts, NetNames, PIDS, RunnerMounts, WORK,
    limits_enforced, net_names,
};

fn refuse(message: impl Into<String>) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: None,
        message: message.into(),
    }
}

fn setup(message: impl Into<String>) -> Refusal {
    Refusal {
        rule: Rule::Setup,
        path: None,
        message: message.into(),
    }
}

/// What every hub-owned container is named before its job id.
pub const NAME_PREFIX: &str = podman::LOCAL_PREFIX;

/// How long the hub waits for an image pull before refusing the job.
pub const PULL_TIMEOUT: Duration = Duration::from_secs(600);

/// The environment of every podman the hub runs (the image check and pull, the job's `podman run`, the leftovers'
/// cleanup): one list, so all of them use one image store.  Rootless podman keeps its store under `XDG_DATA_HOME` (else
/// `~/.local/share`) and reads its configuration from `XDG_CONFIG_HOME` and the `CONTAINERS_*` files; a job that saw
/// fewer of these than the pull did looked in another store and found no image.  `DBUS_SESSION_BUS_ADDRESS` is how
/// podman reaches the user's systemd, which applies the job's limits ([`check_limits`]) when `XDG_RUNTIME_DIR` is not
/// the session's own.
pub fn podman_env(shell: &ShellEnv) -> Vec<(OsString, OsString)> {
    shell.build(
        &[
            "PATH",
            stig::HOME_VAR,
            "USER",
            "LOGNAME",
            "LANG",
            stig::SYSTEM_RUNTIME_VAR,
            "DBUS_SESSION_BUS_ADDRESS",
            stig::Xdg::Data.var(),
            stig::Xdg::Config.var(),
            "CONTAINERS_CONF",
            "CONTAINERS_STORAGE_CONF",
            "CONTAINERS_REGISTRIES_CONF",
        ],
        &[],
        &[],
    )
}

/// The container name of job ID (an id of `[a-z0-9]`, as the runner makes them).
pub fn name_of(id: &str) -> Result<String, Refusal> {
    podman::name_of(NAME_PREFIX, id).map_err(|r| refuse(r.message))
}

/// The reference pinned by digest that the allow-list holds for NAME.
pub fn resolve<'a>(caps: &'a Caps, name: &str) -> Result<&'a str, Refusal> {
    podman::resolve(caps, name).map_err(|r| refuse(r.message))
}

/// The placement of the hub's own jobs: `drgnx-job-<id>`, labelled with the hub's OWNER tag, in SLICE (the job's
/// `drgnx-job-<id>.slice`, beside its scope) when systemd runs the jobs.
pub fn placement(owner: &str, slice: Option<&str>) -> podman::RunnerArgs {
    let mut p = podman::RunnerArgs::local(owner);
    p.cgroup_parent = slice.map(String::from);
    p
}

/// This hub's tag in container names and labels: the 8 hex of its socket's name (`hub-<tag>.sock`), which the hash of
/// its data dir makes.
pub fn owner_tag(b: &saman::Blocking) -> String {
    tag_of(&runstav::paths::socket_path(
        b,
        &runstav::paths::Env::process(),
    ))
}

/// The tag in the hub's socket name SOCKET (`hub-<tag>.sock`); `00000000` for a name of another shape.
pub fn tag_of(socket: &Path) -> String {
    socket
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("hub-")?.strip_suffix(".sock"))
        .unwrap_or("00000000")
        .to_string()
}

/// The `podman run` arguments (without the program) for REQ under CAPS: the shared builder with the hub's own
/// placement ([`placement`] of OWNER, in SLICE).
pub fn argv(
    req: &ContainerReq,
    caps: &Caps,
    owner: &str,
    slice: Option<&str>,
) -> Result<Vec<OsString>, Refusal> {
    podman::argv(req, caps, &placement(owner, slice)).map_err(|r| refuse(r.message))
}

/// The label of what attempt N of a job runs in (its container, its sidecar), so the sweep at a hub's start tells the
/// live attempt's from an earlier one's ([`remove_leftovers`]).
pub fn attempt_label(n: u32) -> String {
    format!("{ATTEMPT_LABEL}={n}")
}

const ATTEMPT_LABEL: &str = "drgnx.attempt";

/// The `podman run` arguments ARGS ([`argv`]) with attempt N's label.
pub fn of_attempt(mut args: Vec<OsString>, n: u32) -> Vec<OsString> {
    args.splice(1..1, ["--label".into(), attempt_label(n).into()]);
    args
}

/// The `podman run` arguments ARGS ([`argv`]) of a container that ends by itself LIMIT_S seconds after its start,
/// whether or not a hub or its podman client still lives (its monitor process holds the limit).
pub fn ended_after(mut args: Vec<OsString>, limit_s: u64) -> Vec<OsString> {
    // an option of the verb, which is the first word
    args.insert(1, format!("--timeout={limit_s}").into());
    args
}

/// Run `podman ARGS`; kill it and say so when it outlives LIMIT.
fn run_limited(
    b: &saman::Blocking,
    shell: &ShellEnv,
    podman: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<jord::tool::Output, Refusal> {
    podman::run_limited(b, podman, args, &podman_env(shell), limit)
        .map_err(|e| setup(e.to_string()))
}

/// Make sure REF (an image pinned by digest) is in the local store: the hub pulls it, a job never does.  A pull that
/// takes longer than LIMIT ([`PULL_TIMEOUT`]) refuses the job.
pub fn ensure_image(
    b: &saman::Blocking,
    shell: &ShellEnv,
    podman: &Path,
    reference: &str,
    limit: Duration,
) -> Result<(), Refusal> {
    if run_limited(b, shell, podman, &["image", "exists", reference], limit)?
        .status
        .success()
    {
        return Ok(());
    }
    let pull = run_limited(b, shell, podman, &["pull", "--quiet", reference], limit)?;
    if pull.status.success() {
        return Ok(());
    }
    Err(Refusal {
        rule: Rule::Setup,
        path: None,
        message: format!(
            "podman could not pull {reference}: {}",
            String::from_utf8_lossy(&pull.stderr).trim()
        ),
    })
}

/// The artifact label of image ID ([`sleipnir::artifact::LABEL`]: the key it was built for), read with this hub's
/// podman and its environment; none: it has none.
pub fn label_of(
    b: &saman::Blocking,
    shell: &ShellEnv,
    podman: &Path,
    id: &str,
) -> Result<Option<String>, Refusal> {
    let format = format!(
        "{{{{ index .Config.Labels \"{}\" }}}}",
        sleipnir::artifact::LABEL
    );
    let out = run_limited(
        b,
        shell,
        podman,
        &["image", "inspect", "--format", &format, id],
        Duration::from_secs(60),
    )?;
    if !out.status.success() {
        return Err(setup(format!(
            "podman image inspect {id}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!s.is_empty() && s != "<no value>").then_some(s))
}

/// Refuse the job unless PODMAN enforces its caps ([`limits_enforced`]), asked within LIMIT; answers the parsed
/// `podman info`, for the networked job's checks (`jord::linux::netcheck`).
pub fn check_limits(
    b: &saman::Blocking,
    shell: &ShellEnv,
    podman: &Path,
    limit: Duration,
) -> Result<serde_json::Value, Refusal> {
    podman::check_limits(b, podman, &podman_env(shell), limit).map_err(|e| setup(e.to_string()))
}

/// At hub start: remove what this hub (OWNER, its tag) left behind (a podman client killed with the hub leaves its
/// container): the containers labelled `drgnx.owner=<OWNER>` of no attempt in LIVE (job to attempt), the jobs' before
/// the sidecars (S11; `sweep::leftovers`, shared with the runners), then the relay images other than PX_CURRENT.  A
/// sibling hub's containers carry another tag and are never touched; ones made before the labels are left (they are
/// `--rm`), and one that names no attempt is its job's live one.  LIVE is asked after the list: a job is live before its
/// container is made, so each container of the list that is a live job's is known.  Each goes by its id: its name may
/// be a new container's by then.  Answers how many containers it removed.
pub fn remove_leftovers(
    b: &saman::Blocking,
    shell: &ShellEnv,
    podman: &Path,
    owner: &str,
    live: &dyn Fn() -> std::collections::HashMap<String, u32>,
    px_current: Option<&str>,
) -> usize {
    let limit = Duration::from_secs(30);
    let label = format!("label=drgnx.owner={owner}");
    let json = |args: &[&str]| {
        run_limited(b, shell, podman, args, limit)
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
    };
    let mut n = 0;
    if let Some(serde_json::Value::Array(mut ps)) =
        json(&["ps", "-a", "--filter", &label, "--format", "json"])
    {
        let live = live();
        ps.retain(|c| {
            let of = |l: &str| c["Labels"][l].as_str();
            let attempt = of("drgnx.job").and_then(|j| live.get(j));
            !attempt.is_some_and(|a| of(ATTEMPT_LABEL).is_none_or(|l| l == a.to_string()))
        });
        // one container a turn: two attempts' can have one name
        let mut left = (vec![], vec![]);
        for c in ps {
            let id = c["Id"].as_str().map(String::from);
            let one = serde_json::Value::Array(vec![c]);
            let l = sleipnir::jobs::sweep::leftovers(
                &one,
                None,
                ("drgnx.owner", owner),
                &std::collections::HashSet::new(),
            );
            left.0
                .extend(l.jobs.into_iter().map(|name| id.clone().unwrap_or(name)));
            left.1.extend(
                l.sidecars
                    .into_iter()
                    .map(|name| id.clone().unwrap_or(name)),
            );
        }
        for c in left.0.iter().chain(&left.1) {
            if run_limited(b, shell, podman, &["rm", "-f", c], limit)
                .is_ok_and(|o| o.status.success())
            {
                n += 1;
            }
        }
    }
    if let Some(current) = px_current
        && let Some(images) = json(&[
            "images",
            "--filter",
            "reference=localhost/drgnx-px",
            "--format",
            "json",
        ])
    {
        for tag in sleipnir::jobs::sweep::old_px_tags(&images, current) {
            // an image a sibling hub's sidecar still runs from stays: `rmi` without force refuses it
            annall::done(
                run_limited(b, shell, podman, &["rmi", &tag], limit),
                "run_limited",
            );
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::launch::NetCell;
    use crate::settings::ContainerImage;
    use std::path::PathBuf;

    const REF: &str = "registry.example/tools@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn test_hosts() -> Vec<(String, Vec<String>)> {
        vec![("packages".into(), vec!["crates.io:443".into()])]
    }

    fn caps() -> Caps {
        Caps {
            images: vec![ContainerImage {
                name: "tools".into(),
                image: REF.into(),
            }],
            memory: "4G".into(),
            cpus: Some(2),
            pids: PIDS,
            net_hosts: test_hosts(),
            proxy: Some(JobNet {
                sidecar: "drgnx-px-0a1b2c3d-x1a".into(),
            }),
            pins: vec![],
        }
    }

    fn req(argv: &[&str]) -> ContainerReq {
        ContainerReq {
            features: vec![],
            image: "tools".into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            worktree: "/work/tree".into(),
            subdir: PathBuf::new(),
            job: "x1a".into(),
            net: false,
            keys: None,
            runner: None,
        }
    }

    fn strs(v: Vec<OsString>) -> Vec<String> {
        v.into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    /// The hub's jobs go through the shared builder with the hub's own placement: its name prefix, the job's own slice
    /// as the only cgroup argument (design §0.3 R2: its scope and its containers in `drgnx-job-<id>.slice`), no runner
    /// label; refusals keep their rule.  The builder's own rows are `jord::linux::podman`'s tests.
    #[test]
    fn the_hub_builds_its_jobs_with_the_shared_argv() {
        let slice = crate::exec::unit::job_slice_name("x1a");
        let a = strs(argv(&req(&["make", "test"]), &caps(), "0a1b2c3d", Some(&slice)).unwrap());
        assert_eq!(a[2..4], ["--name", "drgnx-job-x1a"]);
        // no build tool's job count is the argv builder's business (`{jobs}` and the jobserver size a build)
        assert!(!a.iter().any(|s| s.contains("CARGO_BUILD_JOBS")), "{a:?}");
        // its deadline passes through from the podman client's environment (design §5.7)
        assert!(
            a.windows(2).any(|w| w == ["-e", "DRGNX_JOB_DEADLINE"]),
            "{a:?}"
        );
        // a job with no keys may swap (M2 of the 2026-12-21 utilization audit, approved by the user)
        assert!(a.windows(2).any(|w| w == ["--memory-swap", "-1"]), "{a:?}");
        assert!(a.contains(&"--oom-score-adj=1000".to_string()));
        let cgroup: Vec<&String> = a
            .iter()
            .filter(|s| s.starts_with("--cgroup-parent"))
            .collect();
        assert_eq!(cgroup, ["--cgroup-parent=drgnx-job-x1a.slice"]);
        assert!(!a.iter().any(|s| s.starts_with("drgnx.runner=")));
        assert_eq!(a[a.len() - 3..], [REF, "make", "test"]);
        // without systemd there is no slice: no cgroup argument at all
        let a = strs(argv(&req(&["make", "test"]), &caps(), "0a1b2c3d", None).unwrap());
        assert!(!a.iter().any(|s| s.starts_with("--cgroup-parent")));
        let mut r = req(&["ls"]);
        r.image = "evil".into();
        assert_eq!(
            argv(&r, &caps(), "0a1b2c3d", None).unwrap_err().rule,
            Rule::Malformed
        );
        assert_eq!(resolve(&caps(), "tools").unwrap(), REF);
    }

    #[test]
    fn the_owner_tag_is_the_sockets_hash() {
        assert_eq!(
            tag_of(Path::new("/run/user/1000/drgnx/hub-1a2b3c4d.sock")),
            "1a2b3c4d"
        );
        assert_eq!(
            tag_of(Path::new("/run/user/1000/drgnx/other.sock")),
            "00000000"
        );
    }

    #[test]
    fn caps_from_settings() {
        let mut v = crate::settings::RuntimeValues {
            agents_job_memory: "512M".into(),
            agents_container_images: caps().images,
            ..Default::default()
        };
        let c = crate::settings::containers::caps(&v);
        // no CPU cap (M7 of the 2026-12-21 utilization audit): the job shares the CPU by its weight
        assert_eq!((c.memory.as_str(), c.cpus, c.pids), ("512M", None, PIDS));
        let a = strs(argv(&req(&["ls"]), &c, "0a1b2c3d", None).unwrap());
        assert!(a.windows(2).any(|w| w == ["--memory", "512M"]));
        assert!(!a.iter().any(|w| w == "--cpus"), "{a:?}");
        // a limit podman would misread is refused
        v.agents_job_memory = "4G --privileged".into();
        let c = crate::settings::containers::caps(&v);
        assert!(argv(&req(&["ls"]), &c, "0a1b2c3d", None).is_err());
        // the job's proxy pins what the setting pins
        v.sandbox_proxy_pins = vec![("registry.corp".into(), "10.0.0.5".parse().unwrap())];
        assert_eq!(
            crate::settings::containers::caps(&v).pins,
            v.sandbox_proxy_pins
        );
    }

    /// AS1-NET-HOSTS-1: the hosts a granted network reaches are the setting's, per tier; the shipped default is the
    /// package registries.
    #[test]
    fn net_hosts_are_the_settings_per_tier() {
        let d = crate::settings::defaults();
        assert!(d.problems.is_empty(), "{:?}", d.problems);
        let hosts =
            crate::sandbox::allowed_hosts(NetCell::ProviderAndPackages, &d.values.agents_net_hosts);
        assert_eq!(hosts.len(), 6);
        assert!(
            hosts.contains(&"crates.io:443".to_string())
                && hosts.contains(&"pypi.org:443".to_string())
        );
        assert_eq!(
            crate::sandbox::allowed_hosts(NetCell::Open, &d.values.agents_net_hosts),
            hosts
        );
        assert!(
            crate::sandbox::allowed_hosts(NetCell::ProviderOnly, &d.values.agents_net_hosts)
                .is_empty()
        );
        // the user's list replaces it
        let mine = vec![("packages".to_string(), vec!["example.org:443".to_string()])];
        assert_eq!(
            crate::sandbox::allowed_hosts(NetCell::ProviderAndPackages, &mine),
            vec!["example.org:443".to_string()]
        );
        let v = crate::settings::RuntimeValues {
            agents_net_hosts: mine.clone(),
            ..Default::default()
        };
        assert_eq!(crate::settings::containers::caps(&v).net_hosts, mine);
    }

    /// The forwarder's port inside the job is the sandbox's proxy port.
    #[test]
    fn the_proxy_port_is_the_sandboxs() {
        assert_eq!(jord::linux::podman::PROXY_PORT, crate::sandbox::PROXY_PORT);
    }
}

#[cfg(test)]
mod name_and_pull_tests {
    use super::*;
    use std::path::PathBuf;

    /// A fake `podman` running BODY, written through `hlaup`: a write fd to it held here would be inherited by a
    /// child another test thread forks meanwhile, and exec'ing the script while that child holds it fails with ETXTBSY
    /// ("Text file busy").
    fn script(b: &saman::Blocking, dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("podman");
        hlaup::write(b, &p, format!("#!/bin/sh\n{body}\n")).unwrap();
        p
    }

    /// The fake podman runs while another thread forks all along (the lib's other tests do): a script written here is
    /// never busy when it is run.
    #[test]
    fn a_fake_podman_runs_while_another_thread_forks() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let forks = {
                let stop = stop.clone();
                saman::spawn_thread("ratatoskr:container", move |b| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        annall::done(
                            crate::proc::Command::new("true").status(b),
                            "std::process::Command::new",
                        );
                    }
                })
                .unwrap()
            };
            let mut busy = vec![];
            for i in 0..200 {
                let dir = d.path().join(i.to_string());
                eitri::fs::create_dir(b, &dir).unwrap();
                let p = script(b, &dir, "echo ok");
                if let Err(e) = crate::proc::Command::new(&p).output(b) {
                    busy.push(e.to_string());
                }
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            saman::join(b, forks).unwrap();
            assert!(
                busy.is_empty(),
                "{} of 200 runs failed: {:?}",
                busy.len(),
                busy.first()
            );
        })
        .unwrap();
    }

    #[test]
    fn podman_info_that_fails_refuses_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = script(b, d.path(), "echo 'no session' >&2; exit 125");
            let e = check_limits(b, &ShellEnv::default(), &p, Duration::from_secs(10)).unwrap_err();
            assert_eq!(e.rule, Rule::Setup);
            assert!(e.message.contains("no session"), "{}", e.message);
        })
        .unwrap();
    }

    #[test]
    fn the_name_is_the_prefix_and_a_plain_id() {
        assert_eq!(name_of("x1a2").unwrap(), "drgnx-job-x1a2");
        for bad in ["", "a b", "a/b", "-rm", "a,b"] {
            assert!(name_of(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_pull_past_the_timeout_refuses_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = script(
                b,
                d.path(),
                "if [ \"$1\" = image ]; then exit 1; fi\nexec sleep 30",
            );
            let e = ensure_image(
                b,
                &ShellEnv::default(),
                &p,
                "r@sha256:0",
                Duration::from_millis(300),
            )
            .unwrap_err();
            assert!(e.message.contains("no progress"), "{}", e.message);
        })
        .unwrap();
    }

    #[test]
    fn leftovers_removal_touches_only_dead_hub_names() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        let ps = r#"[{"Names":["drgnx-job-dead"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"dead"}},
{"Names":["drgnx-px-aaaa1111-dead"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"dead"}},
{"Names":["drgnx-job-live"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"live"}},
{"Names":["drgnx-job-sib"],"Labels":{"drgnx.owner":"bbbb2222","drgnx.job":"sib"}},
{"Names":["other"],"Labels":{}}]"#;
        let images =
            r#"[{"Names":["localhost/drgnx-px:00aa"]},{"Names":["localhost/drgnx-px:11bb"]}]"#;
        let p = script(b,
            d.path(),
            &format!(
                "echo \"$@\" >> {}\nif [ \"$1\" = ps ]; then echo '{ps}'; fi\nif [ \"$1\" = images ]; then echo '{images}'; fi",
                log.display()
            ),
        );
        let live = || [("live".to_string(), 1)].into_iter().collect();
        let n = remove_leftovers(b,
            &ShellEnv::default(),
            &p,
            "aaaa1111",
            &live,
            Some("localhost/drgnx-px:11bb"),
        );
        assert_eq!(n, 2);
        let said = eitri::fs::read_to_string(b, &log).unwrap();
        assert!(
            said.contains("ps -a --filter label=drgnx.owner=aaaa1111"),
            "{said}"
        );
        let (j, s) = (
            said.find("rm -f drgnx-job-dead")
                .expect("the dead job goes"),
            said.find("rm -f drgnx-px-aaaa1111-dead")
                .expect("its sidecar goes"),
        );
        assert!(j < s, "the job's container before its sidecar: {said}");
        assert!(
            !said.contains("rm -f drgnx-job-live") && !said.contains("rm -f drgnx-job-sib"),
            "{said}"
        );
        assert!(
            said.contains("rmi localhost/drgnx-px:00aa")
                && !said.contains("rmi localhost/drgnx-px:11bb"),
            "{said}"
        );
    }).unwrap();
    }

    /// A job that runs again has a new container beside what its earlier attempt left: the old one goes and the new one
    /// stays, each by its own id (both can have the same name). What is live is asked after the list, so a job that
    /// started before the list was made is always known.
    #[test]
    fn leftovers_removal_knows_the_attempt() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("log");
            let ps = r#"[{"Id":"c1","Names":["drgnx-job-again"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"again","drgnx.attempt":"1"}},
{"Id":"c2","Names":["drgnx-job-again"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"again","drgnx.attempt":"2"}},
{"Id":"c3","Names":["drgnx-job-before"],"Labels":{"drgnx.owner":"aaaa1111","drgnx.job":"before"}}]"#;
            let p = script(
                b,
                d.path(),
                &format!(
                    "echo \"$@\" >> {}\nif [ \"$1\" = ps ]; then echo '{ps}'; fi",
                    log.display()
                ),
            );
            let live = || {
                assert!(
                    eitri::fs::read_to_string(b, &log).is_ok_and(|t| t.starts_with("ps ")),
                    "asked before the list"
                );
                [("again".to_string(), 2), ("before".to_string(), 1)]
                    .into_iter()
                    .collect()
            };
            let n = remove_leftovers(b, &ShellEnv::default(), &p, "aaaa1111", &live, None);
            let said = eitri::fs::read_to_string(b, &log).unwrap();
            let removed: Vec<&str> = said.lines().filter(|l| l.starts_with("rm ")).collect();
            assert_eq!((n, removed), (1, vec!["rm -f c1"]), "{said}");
        })
        .unwrap();
    }
}
