//! The argv of a podman run: what `argv` and `on_runner` give for each request (split out of `podman.rs`).

use super::*;

const REF: &str = "registry.example/tools@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

pub(super) const TAG: &str = "0a1b2c3d";

pub(super) fn caps() -> Caps {
    Caps {
        images: vec![ContainerImage {
            name: "tools".into(),
            image: REF.into(),
        }],
        memory: "4G".into(),
        cpus: Some(2),
        pids: PIDS,
        net_hosts: vec![("packages".into(), vec!["crates.io:443".into()])],
        proxy: Some(JobNet {
            sidecar: "drgnx-px-0a1b2c3d-x1a".into(),
        }),
        pins: vec![],
    }
}

/// [D] pure: caps with no CPU cap give no `--cpus` (no CPU quota on the container); a cap a setting asks for is passed.
#[test]
fn no_cpu_cap_gives_no_cpus_flag() {
    let none = Caps {
        cpus: None,
        ..caps()
    };
    let ra = RunnerArgs::local(TAG);
    let a = argv(&req(&["ls"]), &none, &ra).map(strs).unwrap();
    assert!(!a.iter().any(|s| s.starts_with("--cpus")), "{a:?}");
    let two = argv(&req(&["ls"]), &caps(), &ra).map(strs).unwrap();
    assert!(two.windows(2).any(|w| w == ["--cpus", "2"]), "{two:?}");
}

/// The caps of a runner job: its sidecar is named by the runner's prefix.
pub(super) fn rcaps() -> Caps {
    Caps {
        proxy: Some(JobNet {
            sidecar: "drgnx-run-px-x1a".into(),
        }),
        ..caps()
    }
}

pub(super) fn req(argv: &[&str]) -> ContainerReq {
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

fn runner_req(argv: &[&str]) -> ContainerReq {
    ContainerReq {
        worktree: "/r/slots/k1".into(),
        runner: Some(RunnerMounts {
            writes_tree: false,
            overlay: None,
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
            git_ro: None,
            jobserver: None,
            trace: None,
            uses: vec![],
            out: None,
            env: vec![],
        }),
        keys: Some(KeyMounts {
            helper: "/r/bin/0.1.0/drgnx-key".into(),
            vars: vec![],
        }),
        ..req(argv)
    }
}

/// [D] A keyed job's command runs as `drgnx-key exec NAME=VAR… -- CMD`: drgnx-key is the entrypoint; the argv holds
/// the names only, and a name podman or a shell would misread is refused.
#[test]
fn a_keyed_job_runs_under_drgnx_key_exec_with_names_only() {
    let mut r = runner_req(&["cargo", "publish"]);
    r.keys.as_mut().unwrap().vars = vec![
        ("CRATES_IO".into(), "CARGO_REGISTRY_TOKEN".into()),
        ("gh-token".into(), "GH_TOKEN".into()),
    ];
    let a = on_runner(&r, &rcaps()).unwrap();
    let image = a.iter().position(|s| s == REF).unwrap();
    assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
    assert_eq!(
        a[image + 1..],
        [
            "exec",
            "CRATES_IO=CARGO_REGISTRY_TOKEN",
            "gh-token=GH_TOKEN",
            "--",
            "cargo",
            "publish"
        ]
    );
    assert!(
        !a.iter()
            .any(|s| s.starts_with("--env") || s.starts_with("--secret"))
    );
    for (name, var) in [
        ("A B", "V"),
        ("A", "1V"),
        ("A=B", "V"),
        ("A", "V-W"),
        ("", "V"),
        ("A", ""),
    ] {
        let mut r = runner_req(&["ls"]);
        r.keys.as_mut().unwrap().vars = vec![(name.into(), var.into())];
        assert!(on_runner(&r, &rcaps()).is_err(), "{name:?} {var:?}");
    }
}

/// [D] A keyed job reads its keys through its own sidecar (`@drgnx-key` in the network namespace it joins), with
/// or without a network grant: it joins the sidecar named for it, gets the proxy variables only when granted a
/// network, and its argv holds no key socket and no label override. A keyed job with no sidecar, or another
/// job's, is refused.
#[test]
fn a_keyed_job_reads_its_keys_through_its_own_sidecar() {
    let r = runner_req(&["ls"]);
    assert!(!r.net);
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
    assert!(!a.iter().any(|s| s.contains("PROXY")), "{a:?}");
    assert!(
        !a.iter()
            .any(|s| s.contains(concat!("key", ".sock")) || s.starts_with("label=")),
        "{a:?}"
    );
    let mut net = runner_req(&["ls"]);
    net.net = true;
    let a = on_runner(&net, &rcaps()).unwrap();
    assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
    assert!(a.iter().any(|s| s == "HTTPS_PROXY=http://127.0.0.1:3128"));
    let none = Caps {
        proxy: None,
        ..caps()
    };
    let e = on_runner(&r, &none).unwrap_err();
    assert!(e.message.contains("keys"), "{}", e.message);
    // caps() names the hub's sidecar for x1a, not this runner's
    assert!(on_runner(&r, &caps()).is_err());
    // an unkeyed job without a grant joins nothing
    let mut plain = runner_req(&["ls"]);
    plain.keys = None;
    let a = on_runner(&plain, &rcaps()).unwrap();
    assert!(a.contains(&"--network=none".to_string()));
}

/// [D] lint: no container job's keys go through a key socket file (they go over the sidecar's `@drgnx-key`): no
/// write to the thread's socket-create attribute, and no key socket file, in the sources of any crate of the hub but
/// the hub's own key server for command jobs on its machine (`exec/keys.rs` and its rows), which no container mounts.
/// Every crate under `crates/hub` is read, so code that moves to another crate is still read, and each file that is
/// allowed a needle must be there and hold it, so a name that went stale fails.
#[test]
fn no_source_makes_or_mounts_a_key_socket() {
    saman::entry(|b| {
        fn walk(b: &saman::Blocking, d: &Path, out: &mut Vec<PathBuf>) {
            for e in eitri::fs::read_dir(b, d).unwrap().flatten() {
                let p = e.path();
                if eitri::fs::is_dir(b, &p) {
                    walk(b, &p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let needles = [concat!("sock", "create"), concat!("key", ".sock")];
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = vec![];
        for e in eitri::fs::read_dir(b, crates).unwrap().flatten() {
            for sub in ["src", "tests"] {
                let dir = e.path().join(sub);
                if eitri::fs::is_dir(b, &dir) {
                    walk(b, &dir, &mut files);
                }
            }
        }
        assert!(files.len() > 20, "the sources: {}", files.len());
        // the files that may name a needle, by their path from `crates/hub`
        let local_key_server = ["leidangr/src/exec/keys.rs", "leidangr/src/exec/tests.rs"];
        // the one writer of the socket-create attribute: the recorder's helper labels the njosn socket for the traced
        // container (`linux/helper/label.rs`, its tests); no other file names the attribute
        let label_writer = [
            "sleipnir/src/linux/helper/label.rs",
            "sleipnir/src/linux/helper/label/tests/rk.rs",
        ];
        let allowed = local_key_server
            .iter()
            .map(|f| (*f, needles[1]))
            .chain(label_writer.iter().map(|f| (*f, needles[0])));
        for (name, needle) in allowed {
            let text = eitri::read_string(b, &crates.join(name), eitri::SMALL_FILE);
            assert!(
                text.is_ok_and(|t| t.contains(needle)),
                "`{name}` is allowed `{needle}` and is not there or does not hold it"
            );
        }
        let call = concat!("with_socket", "_label(");
        let mut hits = vec![];
        let mut calls = vec![];
        for f in files {
            let text = eitri::read_string(b, std::path::Path::new(&f), eitri::SMALL_FILE).unwrap();
            let rel = f.strip_prefix(crates).unwrap();
            let local = local_key_server.iter().any(|s| rel == Path::new(s));
            let writer = label_writer.iter().any(|s| rel == Path::new(s));
            let lines: Vec<&str> = text.lines().collect();
            for (i, l) in lines.iter().enumerate() {
                if needles.iter().any(|n| {
                    l.contains(n) && !(local && *n == needles[1]) && !(writer && *n == needles[0])
                }) {
                    hits.push(format!("{}:{}: {}", f.display(), i + 1, l.trim()));
                }
                // the label wraps one thing: the bind of the njosn socket. Every call outside the writer's own file and
                // its tests is the recorder's, and the lines of its call hold that bind and no key socket
                if l.contains(call) && !writer {
                    let at: String = lines[i..lines.len().min(i + 8)].join("\n");
                    calls.push((f.display().to_string(), i + 1, at));
                }
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
        assert_eq!(calls.len(), 1, "the label wraps one bind: {calls:#?}");
        let (file, line, at) = &calls[0];
        assert!(
            file.ends_with("sleipnir/src/linux/helper/recorder.rs"),
            "{file}:{line}"
        );
        assert!(at.contains("listen_unix(b, &sock)"), "{file}:{line}: {at}");
        assert!(
            !at.contains("key") && !at.contains("drgnx-key"),
            "{file}:{line}: {at}"
        );
    })
    .unwrap();
}

/// A keyed job of the hub's own runs as a runner's does: its copy of `drgnx-key` mounted read-only as the
/// entrypoint, the names only in its argv, and its keys read through its own sidecar (the hub's name for it), with
/// or without a network grant.
#[test]
fn a_keyed_job_here_runs_under_drgnx_key_through_its_sidecar() {
    let mut r = req(&["make", "publish"]);
    r.keys = Some(KeyMounts {
        helper: "/d/jobs/x1a/drgnx-key".into(),
        vars: vec![("CRATES_IO".into(), "CRATES_IO".into())],
    });
    let a = local(&r, &caps()).unwrap();
    assert!(a.contains(&"--network=container:drgnx-px-0a1b2c3d-x1a".to_string()));
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/d/jobs/x1a/drgnx-key:/run/drgnx/key:ro,Z"])
    );
    assert!(!a.iter().any(|s| s.contains("PROXY")), "{a:?}");
    let image = a.iter().position(|s| s == REF).unwrap();
    assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
    assert_eq!(
        a[image + 1..],
        ["exec", "CRATES_IO=CRATES_IO", "--", "make", "publish"]
    );
    let none = Caps {
        proxy: None,
        ..caps()
    };
    assert!(local(&r, &none).unwrap_err().message.contains("keys"));
    // a runner's sidecar is never joined here
    assert!(local(&r, &rcaps()).is_err());
}

/// [D] No job, keyed or not, here or on a runner, carries a label override.
#[test]
fn no_job_carries_a_label_override() {
    let mut r = runner_req(&["ls"]);
    r.keys = None;
    for a in [
        on_runner(&runner_req(&["ls"]), &rcaps()).unwrap(),
        on_runner(&r, &caps()).unwrap(),
        local(&req(&["ls"]), &caps()).unwrap(),
    ] {
        assert!(!a.iter().any(|s| s.starts_with("label=")), "{a:?}");
    }
}

pub(super) fn strs(v: Vec<OsString>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect()
}

pub(super) fn local(r: &ContainerReq, c: &Caps) -> Result<Vec<String>, Refusal> {
    argv(r, c, &RunnerArgs::local(TAG)).map(strs)
}

pub(super) fn on_runner(r: &ContainerReq, c: &Caps) -> Result<Vec<String>, Refusal> {
    argv(
        r,
        c,
        &RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice"),
    )
    .map(strs)
}

/// [D]
#[test]
fn argv_has_exactly_the_fixed_flags() {
    let a = local(&req(&["make", "test"]), &caps()).unwrap();
    let want: Vec<String> = [
        "run",
        "--rm",
        "--name",
        "drgnx-job-x1a",
        "--pull=never",
        "--userns=keep-id",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--ulimit",
        "core=1",
        "--init",
        "--tmpfs",
        "/tmp",
        "--pids-limit",
        "512",
        "--memory",
        "4G",
        "--memory-swap",
        "-1",
        "--cpus",
        "2",
        "--oom-score-adj=1000",
        "--cgroup-conf=memory.oom.group=1",
        "--label",
        "drgnx.owner=0a1b2c3d",
        "--label",
        "drgnx.job=x1a",
        "--network=none",
        "-e",
        "GIT_NO_LAZY_FETCH=1",
        "-e",
        "DRGNX_JOB_DEADLINE",
        "-v",
        "/work/tree:/work:z",
        "-w",
        "/work",
        REF,
        "make",
        "test",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(a, want);
    // on a runner: the slice, the label and the runner's name, and nothing else changes before the mounts
    let r = on_runner(&req(&["make", "test"]), &caps()).unwrap();
    let at = r.iter().position(|s| s == "--network=none").unwrap();
    let mut head = want[..24].to_vec();
    head[3] = "drgnx-run-x1a".into();
    head.extend(
        [
            "--cgroup-parent=drgnx-runner-work-x1a.slice",
            "--label",
            "drgnx.runner=hub1",
            "--label",
            "drgnx.job=x1a",
        ]
        .map(String::from),
    );
    assert_eq!(r[..at], head[..]);
}

/// [D] A keyed job's `--memory-swap` is its `--memory` (its secret never reaches swap); any other job's is `-1`: it
/// may swap (the allocator design 5.3.5).
#[test]
fn swap_equals_memory() {
    for m in ["512M", "4G", "1T"] {
        let c = Caps {
            memory: m.into(),
            ..caps()
        };
        let keyed = on_runner(
            &runner_req(&["ls"]),
            &Caps {
                memory: m.into(),
                ..rcaps()
            },
        )
        .unwrap();
        let plain = local(&req(&["ls"]), &c).unwrap();
        for (a, swap) in [(keyed, m), (plain, "-1")] {
            assert!(a.windows(2).any(|w| w == ["--memory", m]));
            assert!(a.windows(2).any(|w| w == ["--memory-swap", swap]), "{a:?}");
            assert_eq!(a.iter().filter(|s| s.starts_with("--memory")).count(), 2);
        }
    }
    // a limit podman would misread is refused
    for bad in ["", "0G", "4G --privileged", "G", "4GG"] {
        assert!(
            local(
                &req(&["ls"]),
                &Caps {
                    memory: bad.into(),
                    ..caps()
                }
            )
            .is_err(),
            "{bad:?}"
        );
    }
}

fn with_feature(f: Feature, allowed: &[Feature]) -> Result<Vec<String>, Refusal> {
    let mut r = req(&["ls"]);
    r.features = vec![f];
    let mut ra = RunnerArgs::local(TAG);
    ra.allowed = allowed.to_vec();
    ra.render_node = Some("/dev/dri/renderD128".into());
    argv(&r, &caps(), &ra).map(strs)
}

/// [D] pure: each opt-in feature a runner allows becomes its podman argument; the same feature not allowed is
/// refused, and so is one for a node that is not a render node.
#[test]
fn a_feature_maps_when_allowed_and_is_refused_otherwise() {
    for (f, arg) in [
        (Feature::Sandbox, "--security-opt=unmask=ALL"),
        (Feature::Udmabuf, "--device=/dev/udmabuf"),
        (Feature::Render, "--device=/dev/dri/renderD128"),
        (Feature::Kvm, "--device=/dev/kvm"),
        (Feature::Fuse, "--device=/dev/fuse"),
    ] {
        let a = with_feature(f, &[f]).unwrap();
        assert!(a.iter().any(|s| s == arg), "{f:?}: {a:?}");
        let e = with_feature(f, &[]).unwrap_err();
        assert!(e.message.contains(f.name()), "{e:?}");
        // another feature's allowance is no allowance
        let other = if f == Feature::Kvm {
            Feature::Sandbox
        } else {
            Feature::Kvm
        };
        assert!(with_feature(f, &[other]).is_err(), "{f:?}");
    }
    let mut r = req(&["ls"]);
    r.features = vec![Feature::Render];
    let mut ra = RunnerArgs::local(TAG);
    ra.allowed = vec![Feature::Render];
    for bad in [
        None,
        Some("/dev/sda"),
        Some("/dev/dri/renderD1 --privileged"),
    ] {
        ra.render_node = bad.map(str::to_string);
        assert!(argv(&r, &caps(), &ra).is_err(), "{bad:?}");
    }
    assert_eq!(Feature::parse("udmabuf"), Some(Feature::Udmabuf));
    assert_eq!(Feature::parse("gpu"), None);
    for f in [Feature::BuildNet, Feature::Sandbox] {
        assert_eq!(Feature::parse(f.name()), Some(f));
    }
}

/// [D] pure (the hub-grammars build of 2026-12-13: "bwrap: Can't mount devpts on /dev/pts: Permission denied" on the
/// desktop runner): the `sandbox` feature gives the container what a namespace sandbox needs, the unmasked paths and
/// no SELinux confinement, and still drops every capability and keeps `no-new-privileges`
#[test]
fn the_sandbox_feature_gives_a_namespace_sandbox_what_it_needs() {
    let a = with_feature(Feature::Sandbox, &[Feature::Sandbox]).unwrap();
    for arg in [
        "--security-opt=unmask=ALL",
        "--security-opt=label=disable",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
    ] {
        assert!(a.iter().any(|s| s == arg), "{arg}: {a:?}");
    }
    // a job without the feature has neither of the two the feature adds
    let plain = with_feature_none();
    for arg in ["--security-opt=unmask=ALL", "--security-opt=label=disable"] {
        assert!(!plain.iter().any(|s| s == arg), "{arg}: {plain:?}");
    }
}

/// [D] pure: `fuse` adds its one device and no other argument; a job without it gets no such device; a `*` row does
/// not give it; the refusal says how the user turns it on.
#[test]
fn the_fuse_feature_adds_only_its_device() {
    let with = with_feature(Feature::Fuse, &[Feature::Fuse]).unwrap();
    let plain = with_feature_none();
    assert!(!plain.iter().any(|s| s.contains("/dev/fuse")), "{plain:?}");
    let without: Vec<&String> = with.iter().filter(|s| *s != "--device=/dev/fuse").collect();
    assert_eq!(without, plain.iter().collect::<Vec<_>>());
    assert_eq!(with.len(), plain.len() + 1);
    let every = [("*".to_string(), Feature::Fuse)];
    assert_eq!(allowed_for("a", &every, &[], false, false), []);
    let own = [("a".to_string(), Feature::Fuse)];
    assert_eq!(allowed_for("a", &own, &[], false, false), [Feature::Fuse]);
    assert_eq!(allowed_for("b", &own, &[], false, false), []);
    let refused = with_feature(Feature::Fuse, &[]).unwrap_err();
    assert!(
        refused
            .message
            .contains("drgnx runner feature RUNNER fuse on --project PROJECT"),
        "{refused:?}"
    );
    assert_eq!(Feature::parse("fuse"), Some(Feature::Fuse));
}

fn with_feature_none() -> Vec<String> {
    let r = req(&["ls"]);
    strs(argv(&r, &caps(), &RunnerArgs::local(TAG)).unwrap())
}

/// [D] pure: the hub's rows allow a project its own features and every project's `*` rows; `kvm` for one project
/// also needs the runner's own list naming it.
#[test]
fn a_runner_allows_what_the_hub_and_its_own_config_both_say() {
    let rows = |v: &[(&str, Feature)]| -> Vec<(String, Feature)> {
        v.iter().map(|(p, f)| (p.to_string(), *f)).collect()
    };
    let own = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
    let r = rows(&[
        ("a", Feature::Render),
        ("b", Feature::Sandbox),
        ("a", Feature::Kvm),
    ]);
    assert_eq!(allowed_for("a", &r, &[], false, false), [Feature::Render]);
    assert_eq!(
        allowed_for("a", &r, &own(&["b"]), false, false),
        [Feature::Render]
    );
    assert_eq!(
        allowed_for("a", &r, &own(&["a"]), false, false),
        [Feature::Render, Feature::Kvm]
    );
    assert_eq!(allowed_for("c", &r, &own(&["c"]), false, false), []);
    // a `mine` runner's kvm for every project needs nothing of the runner's
    assert_eq!(
        allowed_for("c", &rows(&[("*", Feature::Kvm)]), &[], false, false),
        [Feature::Kvm]
    );
}

/// [D] pure (the nested-containers design, 2): `nested-containers` needs the project's own row and the runner's own
/// offer; a `*` row never gives it
#[test]
fn nested_containers_needs_the_projects_row_and_the_runners_offer() {
    let rows = |v: &[(&str, Feature)]| -> Vec<(String, Feature)> {
        v.iter().map(|(p, f)| (p.to_string(), *f)).collect()
    };
    let n = Feature::NestedContainers;
    assert_eq!(allowed_for("a", &rows(&[("a", n)]), &[], false, true), [n]);
    assert_eq!(allowed_for("a", &rows(&[("a", n)]), &[], false, false), []);
    assert_eq!(allowed_for("a", &rows(&[("b", n)]), &[], false, true), []);
    assert_eq!(allowed_for("a", &rows(&[("*", n)]), &[], false, true), []);
    // the offer gives nothing without a row, and takes nothing else away
    assert_eq!(
        allowed_for("a", &rows(&[("a", Feature::Sandbox)]), &[], false, false),
        [Feature::Sandbox]
    );
}

/// [D] pure: `runner.conf` names the projects that may have kvm; other lines, sections and bad names are ignored.
#[test]
fn the_runner_conf_lists_the_kvm_projects() {
    let t = "# a runner\n[other]\nkvm = [\"x\"]\n[features]\nkvm = [\"a\", \"b-1\" , \"bad name\", \"\"]\n";
    assert_eq!(kvm_projects(t), ["a", "b-1"]);
    assert!(kvm_projects("[features]\nrender = [\"a\"]\n").is_empty());
    assert!(kvm_projects("").is_empty());
}

/// [D] pure: the network feature belongs to an artifact build; a container job that names it is refused even
/// when allowed, and a job that names no feature gets no device and no unmask.
#[test]
fn build_net_is_never_a_container_job_feature() {
    assert!(with_feature(Feature::BuildNet, &[Feature::BuildNet]).is_err());
    let a = local(&req(&["ls"]), &caps()).unwrap();
    assert!(
        !a.iter()
            .any(|s| s.starts_with("--device") || s.contains("unmask"))
    );
}

/// [D] Locally the worktree is the one mount.
#[test]
fn only_the_worktree_is_mounted() {
    let a = local(&req(&["ls"]), &caps()).unwrap();
    assert_eq!(a.iter().filter(|s| *s == "-v").count(), 1);
    assert!(
        !a.iter()
            .any(|s| s.starts_with("--mount") || s.starts_with("--volume"))
    );
    assert!(
        !a.iter()
            .any(|s| s == "--privileged" || s.starts_with("--device"))
    );
    for bad in ["/a:/etc:rw", "/a,b", "rel/path"] {
        let mut r = req(&["ls"]);
        r.worktree = bad.into();
        assert!(local(&r, &caps()).is_err(), "{bad}");
    }
}

/// [D] (Task 10) No argv the builder makes names a build tool's job count: `{jobs}` and the jobserver size a job's
/// parallelism, never an env var of the argv builder's own.
#[test]
fn no_cargo_env_in_any_argv() {
    let mut served = runner_req(&["make"]);
    let m = served.runner.as_mut().unwrap();
    m.git_ro = Some(git_ro_at("/r/jobs/x1a.1/git"));
    // the `.git` mountpoint needs the attempt's own layer
    m.writes_tree = true;
    m.jobserver = Some("/r/jobserver/pool".into());
    for a in [
        on_runner(&served, &rcaps()).unwrap(),
        on_runner(&runner_req(&["make"]), &rcaps()).unwrap(),
        local(&req(&["make"]), &caps()).unwrap(),
    ] {
        assert!(!a.iter().any(|s| s.contains("CARGO_BUILD_JOBS")), "{a:?}");
    }
}

/// [D] (Task 9) A job without `git = "ro"` sees no git dir: no mount and no `GIT_DIR` or `GIT_WORK_TREE`, and the
/// slot itself holds no `.git`; the job asks for one only through its pack.
#[test]
fn a_job_without_git_ro_sees_no_git_dir() {
    let a = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
    assert!(!a.iter().any(|s| s.contains(GIT_DIR_INSIDE)), "{a:?}");
    assert!(
        !a.iter()
            .any(|s| s.starts_with("GIT_DIR") || s.starts_with("GIT_WORK_TREE")),
        "{a:?}"
    );
    // every job stops a lazy fetch from reaching out through a git dir it was given
    assert!(
        a.windows(2).any(|w| w == ["-e", "GIT_NO_LAZY_FETCH=1"]),
        "{a:?}"
    );
}

/// A `git = "ro"` job's git dir at DIR, with the mirror's objects at a path beside it.
fn git_ro_at(dir: &str) -> crate::gitro::GitRo {
    crate::gitro::GitRo {
        dir: dir.into(),
        objects: "/r/git/drgnx-4a7b59f6/objects".into(),
    }
}

/// [D] (Task 9; the proof run of 2026-12-13) A `git = "ro"` job gets its git dir read-only as the source's own `.git`
/// (`/work/.git`, where git finds it by itself), and the mirror's objects its alternates name, read-only at the inside
/// path (a host path is not in the container: `git log` failed with "unable to normalize alternate object path"); no
/// other mount changes. No variable of the job's environment names a repository: a `GIT_DIR` reached every child, and a
/// test's own `git init` wrote into the read-only dir (`cannot copy ... to '/gitdir/description'`, 375 tests).
#[test]
fn a_git_ro_dir_is_mounted_read_only_as_the_sources_dot_git() {
    let mut r = runner_req(&["git", "describe"]);
    r.runner.as_mut().unwrap().git_ro = Some(git_ro_at("/r/jobs/x1a.1/git"));
    // the mountpoint is made in the attempt's own layer: a source mounted read-only has none
    assert!(on_runner(&r, &rcaps()).is_err(), "no layer, no mountpoint");
    r.runner.as_mut().unwrap().writes_tree = true;
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/r/jobs/x1a.1/git:/work/.git:ro,z"]),
        "{a:?}"
    );
    let objects = format!(
        "/r/git/drgnx-4a7b59f6/objects:{}:ro,z",
        crate::gitro::GIT_OBJECTS_INSIDE
    );
    assert!(a.windows(2).any(|w| w == ["-v", objects.as_str()]), "{a:?}");
    // no `GIT_DIR`, `GIT_WORK_TREE` or any other variable that names a repository (`GIT_NO_LAZY_FETCH` is a switch)
    let named: Vec<&String> = a
        .windows(2)
        .filter(|w| w[0] == "-e")
        .map(|w| &w[1])
        .filter(|v| v.starts_with("GIT_") && !v.starts_with("GIT_NO_LAZY_FETCH="))
        .collect();
    assert!(named.is_empty(), "{named:?}");
    // a path podman would read as more than one value is refused
    r.runner.as_mut().unwrap().git_ro = Some(git_ro_at("/r/jobs/x1a.1/git:rw"));
    assert!(on_runner(&r, &rcaps()).is_err());
}

/// [D] (Task 10a) A job that takes part in the jobserver gets the fifo and the flags that name it, and no other
/// job does.
#[test]
fn a_jobserver_job_gets_the_fifo_and_makeflags() {
    let mut r = runner_req(&["make"]);
    r.runner.as_mut().unwrap().jobserver = Some("/r/jobserver/pool".into());
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(
        a.windows(2)
            .any(|w| w == ["-v", "/r/jobserver/pool:/jobserver:rw,z"]),
        "{a:?}"
    );
    // one standard variable: a tool that reads another name takes it from its preset's `env`
    assert!(
        a.windows(2)
            .any(|w| w == ["-e", "MAKEFLAGS=--jobserver-auth=fifo:/jobserver"]),
        "{a:?}"
    );
    let none = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
    assert!(!none.iter().any(|s| s.contains("jobserver")), "{none:?}");
}

/// A cache folder is shared by the project's jobs that run at once (a compiler cache of a clippy, a build and a doctest
/// job). `Z` gives the folder this container's own SELinux label and takes the label from every other running job,
/// which then cannot make a new file in it (sccache: `failed to create directory /cache/sccache/preprocessor:
/// Permission denied`). So a cache mounts with `z`, the label all containers share.
#[test]
fn a_cache_mounts_with_the_shared_selinux_label() {
    let mut r = runner_req(&["make"]);
    r.runner.as_mut().unwrap().caches.push(CacheMount {
        host: "/r/cache/p/public/author/sccache".into(),
        inside: "/cache/sccache".into(),
        gate_ro: Some(("/r/cache/p/public/gate/sccache".into(), "sccache".into())),
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    let cache_mounts: Vec<&String> = a
        .windows(2)
        .filter(|w| w[0] == "-v" && w[1].contains(":/cache"))
        .map(|w| &w[1])
        .collect();
    assert_eq!(cache_mounts.len(), 3, "{a:?}");
    for m in cache_mounts {
        assert!(
            m.ends_with(",z"),
            "{m} must carry the shared label `z`: {a:?}"
        );
    }
}

/// [D] A runner job's mounts are exactly the design's set: the source `ro,z` (`rw,Z` for a private copy), the
/// target, each cache, the key socket and helper; a grant adds no mount. No other `-v`.
#[test]
fn runner_argv_mounts_exactly_the_set() {
    let mounts = |a: &[String]| -> Vec<String> {
        a.windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| w[1].clone())
            .collect()
    };
    let a = on_runner(&runner_req(&["make"]), &rcaps()).unwrap();
    assert_eq!(
        mounts(&a),
        [
            "/r/slots/k1:/work:ro,z",
            "/r/slots/k1-target:/outputs/target:rw,Z",
            "/r/cache/p/public/cargo:/cache/cargo:rw,z",
            "/r/bin/0.1.0/drgnx-key:/run/drgnx/key:ro,Z",
        ]
    );
    // the output's variable is the stage's own `env` (from its preset): the builder sets none
    assert!(!a.iter().any(|s| s.contains("TARGET_DIR")), "{a:?}");
    // the job's deadline passes through from job-exec's environment (design §5.7)
    assert!(
        a.windows(2).any(|w| w == ["-e", "DRGNX_JOB_DEADLINE"]),
        "{a:?}"
    );
    assert!(!a.iter().any(|s| s.starts_with("--mount")
        || s.starts_with("--volume")
        || s.starts_with("--device")));
    // a writer gets its private copy read-write; no keys, no caches: those mounts go
    let mut r = runner_req(&["make"]);
    let m = r.runner.as_mut().unwrap();
    m.writes_tree = true;
    m.caches.clear();
    r.keys = None;
    r.net = true;
    let a = on_runner(&r, &rcaps()).unwrap();
    assert_eq!(
        mounts(&a),
        [
            "/r/slots/k1:/work:rw,Z",
            "/r/slots/k1-target:/outputs/target:rw,Z"
        ]
    );
    // [D] (step 9: the rust build red at /work/Cargo.lock, pnpm's per-package node_modules) a stage with its own
    // layer mounts the slot as that layer's read-only lower one: what it writes goes to the attempt's upper folder (the
    // runner's own mount, bound in at its point)
    let mut r = runner_req(&["make"]);
    r.runner.as_mut().unwrap().overlay = Some(Overlay {
        upper: "/r/jobs/x1a.1/tree.upper".into(),
        work: "/r/jobs/x1a.1/tree.work".into(),
        below: vec![],
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert_eq!(mounts(&a)[0], "/r/jobs/x1a.1/tree.work.mnt:/work:rw");
    // a private copy is written in place: no layer over it
    r.runner.as_mut().unwrap().writes_tree = true;
    let a = on_runner(&r, &rcaps()).unwrap();
    assert_eq!(mounts(&a)[0], "/r/slots/k1:/work:rw,Z");
    // a cache that would shadow the source, an output or our sockets, or climb out, is refused
    for inside in [
        "/work",
        "/work/x",
        "/outputs",
        "/outputs/target",
        "/run/drgnx/x",
        "cache",
        "/a/../work",
        "/a:b",
        "/tmp",
    ] {
        let mut r = runner_req(&["make"]);
        r.runner.as_mut().unwrap().caches[0].inside = inside.into();
        assert!(on_runner(&r, &rcaps()).is_err(), "{inside}");
    }
    // a slice or hub id podman would read as more than one value is refused (unkeyed: no sidecar name to match)
    let mut unkeyed = runner_req(&["ls"]);
    unkeyed.keys = None;
    for (slice, hub) in [
        ("x.slice --privileged", "h"),
        ("x", "h"),
        ("x.slice", "h,i"),
        ("x.slice", "-h"),
    ] {
        assert!(
            argv(
                &unkeyed,
                &caps(),
                &RunnerArgs::runner("drgnx-run", hub, slice)
            )
            .is_err(),
            "{slice} {hub}"
        );
    }
}

/// [D]
#[test]
fn image_off_the_list_refused() {
    let mut r = req(&["ls"]);
    r.image = "evil".into();
    let e = local(&r, &caps()).unwrap_err();
    assert!(
        e.message.contains("agents-container-images"),
        "{}",
        e.message
    );
    r.image = REF.into();
    assert!(local(&r, &caps()).is_err());
    let mut c = caps();
    c.images[0].image = "registry.example/tools:latest".into();
    assert!(local(&req(&["ls"]), &c).is_err());
    assert!(
        local(
            &req(&["ls"]),
            &Caps {
                images: vec![],
                ..caps()
            }
        )
        .is_err()
    );
}

/// [D] What follows the image is the job's command, and never a podman option, local or on a runner.
#[test]
fn argv_after_the_image_never_reaches_podman_options() {
    let nasty = ["--privileged", "-v", "/:/host", "--network=host", "--rm"];
    for (a, mounts) in [
        (local(&req(&nasty), &caps()).unwrap(), 1),
        (on_runner(&runner_req(&nasty), &rcaps()).unwrap(), 4),
    ] {
        let at = a.iter().position(|s| s == REF).unwrap();
        assert_eq!(a[at + 1..], nasty.map(String::from));
        assert!(
            a[..at]
                .iter()
                .all(|s| !s.contains("host") && s != "--privileged")
        );
        assert_eq!(a[..at].iter().filter(|s| *s == "-v").count(), mounts);
    }
    assert!(local(&req(&[]), &caps()).is_err());
}

/// [D]
#[test]
fn network_none_unless_granted() {
    let a = local(&req(&["ls"]), &caps()).unwrap();
    assert!(a.contains(&"--network=none".to_string()));
    let mut r = req(&["ls"]);
    r.net = true;
    let a = local(&r, &caps()).unwrap();
    assert!(a.contains(&"--network=container:drgnx-px-0a1b2c3d-x1a".to_string()));
    assert!(!a.contains(&"--network=none".to_string()));
    assert_eq!(a.iter().filter(|s| s.starts_with("--network")).count(), 1);
    // a sidecar that is not this job's own is never joined: another job's, another hub's, a host network
    for other in ["drgnx-px-0a1b2c3d-x1b", "drgnx-px-ffffffff-x1a", "host", ""] {
        let c = Caps {
            proxy: Some(JobNet {
                sidecar: other.into(),
            }),
            ..caps()
        };
        assert!(local(&r, &c).is_err(), "{other:?}");
    }
    // a grant with no proxy is refused, never turned into the host's network
    assert!(
        local(
            &r,
            &Caps {
                proxy: None,
                ..caps()
            }
        )
        .is_err()
    );
}

/// The flags of a networked job in order, for NAME, the labels and the sidecar it joins.
fn networked(name: &str, between: &[&str], labels: [&str; 2], sidecar: &str) -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "run",
        "--rm",
        "--name",
        name,
        "--pull=never",
        "--userns=keep-id",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--ulimit",
        "core=1",
        "--init",
        "--tmpfs",
        "/tmp",
        "--pids-limit",
        "512",
        "--memory",
        "4G",
        "--memory-swap",
        "-1",
        "--cpus",
        "2",
        "--oom-score-adj=1000",
        "--cgroup-conf=memory.oom.group=1",
    ];
    v.extend(between);
    v.extend(["--label", labels[0], "--label", labels[1]]);
    let net = format!("--network=container:{sidecar}");
    v.push(&net);
    v.extend([
        "-e",
        "GIT_NO_LAZY_FETCH=1",
        "-e",
        "DRGNX_JOB_DEADLINE",
        "-v",
        "/work/tree:/work:z",
        "-w",
        "/work",
        "-e",
        "HTTP_PROXY=http://127.0.0.1:3128",
        "-e",
        "HTTPS_PROXY=http://127.0.0.1:3128",
        "-e",
        "http_proxy=http://127.0.0.1:3128",
        "-e",
        "https_proxy=http://127.0.0.1:3128",
        "-e",
        "NO_PROXY=localhost,127.0.0.1,::1",
        "-e",
        "no_proxy=localhost,127.0.0.1,::1",
        REF,
        "ls",
        "-l",
    ]);
    v.iter().map(|s| s.to_string()).collect()
}

/// [D] A job granted network joins its sidecar's namespace and nothing else changes: no `--dns`, no `--sysctl`,
/// no network mount, no entrypoint, the six proxy variables on the sidecar's loopback.
#[test]
fn a_networked_job_has_exactly_these_flags() {
    let mut r = req(&["ls", "-l"]);
    r.net = true;
    assert_eq!(
        local(&r, &caps()).unwrap(),
        networked(
            "drgnx-job-x1a",
            &[],
            ["drgnx.owner=0a1b2c3d", "drgnx.job=x1a"],
            "drgnx-px-0a1b2c3d-x1a"
        )
    );
    assert_eq!(
        on_runner(&r, &rcaps()).unwrap(),
        networked(
            "drgnx-run-x1a",
            &["--cgroup-parent=drgnx-runner-work-x1a.slice"],
            ["drgnx.runner=hub1", "drgnx.job=x1a"],
            "drgnx-run-px-x1a"
        )
    );
    let a = local(&r, &caps()).unwrap();
    for never in [
        "--dns",
        "--dns=none",
        "--add-host",
        "--entrypoint",
        "--sysctl",
    ] {
        assert!(!a.iter().any(|s| s.starts_with(never)), "{never}");
    }
}

/// [D] A job without a grant is today's argv, plus the owner's labels, whether or not caps hold a sidecar.
#[test]
fn a_job_without_network_is_unchanged() {
    let a = local(&req(&["ls", "-l"]), &caps()).unwrap();
    let none = Caps {
        proxy: None,
        ..caps()
    };
    assert_eq!(a, local(&req(&["ls", "-l"]), &none).unwrap());
    let mut want = networked(
        "drgnx-job-x1a",
        &[],
        ["drgnx.owner=0a1b2c3d", "drgnx.job=x1a"],
        "unused",
    );
    // the proxy variables go, each with its `-e`
    let proxy = |s: &String| s.contains("PROXY") || s.contains("_proxy");
    let mut i = 0;
    while i + 1 < want.len() {
        if want[i] == "-e" && proxy(&want[i + 1]) {
            want.drain(i..i + 2);
        } else {
            i += 1;
        }
    }
    let at = want
        .iter()
        .position(|s| s.starts_with("--network"))
        .unwrap();
    want[at] = "--network=none".into();
    assert_eq!(a, want);
    // without job labels: exactly the argv from before the relay
    let mut ra = RunnerArgs::local(TAG);
    ra.job_labels = false;
    let b = argv(&req(&["ls", "-l"]), &none, &ra).map(strs).unwrap();
    assert!(!b.iter().any(|s| s.starts_with("drgnx.")));
    // no labels and no deadline
    assert_eq!(b.len() + 6, a.len());
}

/// [D] The proxy variables never exempt the reserved name the host's grants use: that name goes through the proxy.
#[test]
fn no_proxy_never_names_the_reserved_host() {
    let mut r = req(&["ls"]);
    r.net = true;
    for a in [
        local(&r, &caps()).unwrap(),
        on_runner(&r, &rcaps()).unwrap(),
    ] {
        let vars: Vec<&String> = a
            .iter()
            .filter(|s| s.starts_with("NO_PROXY=") || s.starts_with("no_proxy="))
            .collect();
        assert_eq!(vars.len(), 2);
        for v in vars {
            assert!(!v.contains("host.drgnx.internal"), "{v}");
            assert_eq!(v.split_once('=').unwrap().1, "localhost,127.0.0.1,::1");
        }
    }
}

/// [D] A keyed job granted network still runs `drgnx-key` as the entrypoint: nothing else sits before it.
#[test]
fn a_keyed_networked_job_keeps_drgnx_key_as_entrypoint() {
    let mut r = runner_req(&["cargo", "publish"]);
    r.keys.as_mut().unwrap().vars = vec![("CRATES_IO".into(), "CARGO_REGISTRY_TOKEN".into())];
    r.net = true;
    let a = on_runner(&r, &rcaps()).unwrap();
    let image = a.iter().position(|s| s == REF).unwrap();
    assert_eq!(a[image - 2..image], ["--entrypoint", "/run/drgnx/key"]);
    assert_eq!(a.iter().filter(|s| *s == "--entrypoint").count(), 1);
    assert_eq!(
        a[image + 1..],
        [
            "exec",
            "CRATES_IO=CARGO_REGISTRY_TOKEN",
            "--",
            "cargo",
            "publish"
        ]
    );
    assert!(a.contains(&"--network=container:drgnx-run-px-x1a".to_string()));
}

fn sidecar(ra: &RunnerArgs, job: &str) -> Result<Vec<String>, Refusal> {
    let n = net_names(ra, job)?;
    sidecar_argv(&n, ra, "localhost/drgnx-px:0123456789abcdef", false).map(strs)
}

/// [D] The sidecar: attached, no tty, the detach keys off (a one-byte read of the default sequence must not detach
/// the channel), `nobody` in podman's own user namespace (no `keep-id`), no network at all, nothing mounted.
#[test]
fn the_sidecar_has_exactly_these_flags() {
    let tail = |name: &str| -> Vec<String> {
        [
            "--network=none",
            "--name",
            name,
            "localhost/drgnx-px:0123456789abcdef",
            "--listen",
            "127.0.0.1:3128",
            "--job-ip",
            "127.0.0.1",
        ]
        .map(String::from)
        .to_vec()
    };
    let head: Vec<String> = [
        "run",
        "-i",
        "--rm",
        "--pull=never",
        "--log-driver=none",
        "--detach-keys=",
        "--user",
        "65534:65534",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--pids-limit",
        "32",
        "--memory",
        "128m",
        "--memory-swap",
        "128m",
        "--cpus",
        "1",
        "--ulimit",
        "core=1",
    ]
    .map(String::from)
    .to_vec();
    let want = |mid: &[&str], name: &str| -> Vec<String> {
        let mut v = head.clone();
        v.extend(mid.iter().map(|s| s.to_string()));
        v.extend(tail(name));
        v
    };
    assert_eq!(
        sidecar(&RunnerArgs::local(TAG), "x1a").unwrap(),
        want(
            &[
                "--label",
                "drgnx.owner=0a1b2c3d",
                "--label",
                "drgnx.job=x1a"
            ],
            "drgnx-px-0a1b2c3d-x1a"
        )
    );
    assert_eq!(
        sidecar(
            &RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice"),
            "x1a"
        )
        .unwrap(),
        want(
            &[
                "--cgroup-parent=drgnx-runner-work-x1a.slice",
                "--label",
                "drgnx.runner=hub1",
                "--label",
                "drgnx.job=x1a"
            ],
            "drgnx-run-px-x1a"
        )
    );
    let a = sidecar(&RunnerArgs::local(TAG), "x1a").unwrap();
    for never in [
        "-t",
        "--tty",
        "--userns=keep-id",
        "-v",
        "--dns",
        "--sysctl",
        "--entrypoint",
    ] {
        assert!(
            !a.iter().any(|s| s == never || s.starts_with(never)),
            "{never}"
        );
    }
    // an image podman would read as an option is refused
    let ra = RunnerArgs::local(TAG);
    let n = net_names(&ra, "x1a").unwrap();
    for bad in ["", "-v", "a b"] {
        assert!(sidecar_argv(&n, &ra, bad, false).is_err(), "{bad:?}");
    }
    // a keyed job's sidecar also takes its keys' listener: `--keys`, last
    let k = strs(sidecar_argv(&n, &ra, "localhost/drgnx-px:0123456789abcdef", true).unwrap());
    let mut plain = a.clone();
    plain.extend(["--keys".into(), KEY_NAME.into()]);
    assert_eq!(k, plain);
}

/// [D] The laptop is a hub and a runner at once, with jobs of the same id: no container name is shared, and a
/// runner whose prefix would reach the hub's names or another runner's sidecars is refused.
#[test]
fn hub_and_runner_names_never_collide() {
    let hub = RunnerArgs::local(TAG);
    let run = RunnerArgs::runner("drgnx-run", "h1", "drgnx-runner-work-x1.slice");
    let mut names = vec![
        name_of(&hub.name_prefix, "x1").unwrap(),
        net_names(&hub, "x1").unwrap().sidecar,
        name_of(&run.name_prefix, "x1").unwrap(),
        net_names(&run, "x1").unwrap().sidecar,
    ];
    assert_eq!(
        names,
        [
            "drgnx-job-x1",
            "drgnx-px-0a1b2c3d-x1",
            "drgnx-run-x1",
            "drgnx-run-px-x1"
        ]
    );
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 4);
    // two hubs differ by tag
    assert_ne!(
        net_names(&hub, "x1").unwrap().sidecar,
        net_names(&RunnerArgs::local("ffffffff"), "x1")
            .unwrap()
            .sidecar
    );
    // the labels tell hub and runner apart
    assert_eq!(
        net_names(&hub, "x1").unwrap().labels,
        ["drgnx.owner=0a1b2c3d", "drgnx.job=x1"]
    );
    assert_eq!(
        net_names(&run, "x1").unwrap().labels,
        ["drgnx.runner=h1", "drgnx.job=x1"]
    );
    // prefixes that would make a runner's names the hub's, or another runner's sidecars
    for prefix in ["drgnx-job", "drgnx-px-0a1b2c3d", "drgnx-run-px", "px"] {
        let ra = RunnerArgs::runner(prefix, "h1", "s.slice");
        assert!(net_names(&ra, "x1").is_err(), "{prefix}");
    }
    // a job id or an owner podman would read as more than a name
    assert!(net_names(&hub, "x 1").is_err());
    assert!(net_names(&RunnerArgs::local("a b"), "x1").is_err());
    assert!(net_names(&RunnerArgs::local("-a"), "x1").is_err());
}

/// [D]
#[test]
fn the_name_is_the_prefix_and_a_plain_id() {
    assert_eq!(name_of(LOCAL_PREFIX, "x1a2").unwrap(), "drgnx-job-x1a2");
    assert_eq!(name_of("bld-run-", "x1").unwrap(), "bld-run-x1");
    // a runner's attempt: its run id
    assert_eq!(name_of("bld-run-", "x1_2").unwrap(), "bld-run-x1_2");
    for bad in ["", "a b", "a/b", "-rm", "a,b", "a_", "a_b", "_1"] {
        assert!(name_of(LOCAL_PREFIX, bad).is_err(), "{bad:?}");
    }
    assert!(name_of("-x", "a").is_err());
}

/// [D] The caps hold only where podman reports cgroup v2, the systemd manager and the memory, pids and cpu
/// controllers; anything else (the cgroupfs fallback with no user session above all) is refused with the reason.
#[test]
fn caps_hold_only_on_v2_with_systemd_and_the_controllers() {
    let info = |v: &str, m: &str, c: &[&str]| serde_json::json!({"host": {"cgroupVersion": v, "cgroupManager": m, "cgroupControllers": c}});
    let all = ["cpuset", "cpu", "io", "memory", "pids"];
    limits_enforced(&info("v2", "systemd", &all)).unwrap();
    let e = limits_enforced(&info("v2", "cgroupfs", &all)).unwrap_err();
    assert!(
        e.message().contains("cgroupfs") && e.message().contains("enable-linger"),
        "{e}"
    );
    let e = limits_enforced(&info("v1", "systemd", &all)).unwrap_err();
    assert!(e.message().contains("cgroup v1"), "{e}");
    let e = limits_enforced(&info("v2", "systemd", &["cpu", "memory"])).unwrap_err();
    assert!(e.message().contains("pids"), "{e}");
    assert!(limits_enforced(&serde_json::json!({})).is_err());
}

/// [D]
#[test]
fn podman_info_that_fails_refuses_the_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("podman");
        hlaup::write(b, &p, "#!/bin/sh\necho 'no session' >&2; exit 125\n").unwrap();
        let e = check_limits(b, &p, &[], Duration::from_secs(10)).unwrap_err();
        assert!(
            e.message().contains("no session") && e.message().contains("refused"),
            "{e}"
        );
    })
    .unwrap();
}

const KEY: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
const IMG_ID: &str = "0123456789abcdef0123456789abcdef";

fn key() -> forseti::ArtifactKey {
    forseti::ArtifactKey(KEY.into())
}

pub(super) fn with_runner(f: impl FnOnce(&mut RunnerMounts)) -> ContainerReq {
    let mut r = runner_req(&["ls"]);
    r.keys = None;
    f(r.runner.as_mut().unwrap());
    r
}

/// [D] A command artifact is a read-only mount at its `/art/NAME`, relabelled shared (`z`).
#[test]
fn a_command_artifact_mounts_read_only_at_its_placeholder() {
    let r = with_runner(|m| {
        m.uses = vec![UseMount::Dir {
            host: "/r/artifacts/p@gate@command@k".into(),
            name: "hub-bin".into(),
        }]
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(
        a.iter()
            .any(|s| s == "/r/artifacts/p@gate@command@k:/art/hub-bin:ro,z"),
        "{a:?}"
    );
    // a name that is not a plain word is refused
    for bad in ["a/b", "..", "a:b", "", "a,b"] {
        let r = with_runner(|m| {
            m.uses = vec![UseMount::Dir {
                host: "/r/artifacts/x".into(),
                name: bad.into(),
            }]
        });
        assert!(on_runner(&r, &rcaps()).is_err(), "{bad:?}");
    }
}

/// [D] A `cow` use is the runner's own overlay over the committed folder with its upper and work folders of the
/// attempt's own, bound in at its mount point: the artifact is never mounted writable, so a write lands in the upper
/// folder and the artifact stays as it was. A path the option string cannot hold safely is refused.
#[test]
fn cow_leaves_the_artifact_unchanged() {
    let cow = |upper: &str, at: Option<&str>| {
        with_runner(|m| {
            m.uses = vec![UseMount::Cow {
                host: "/r/artifacts/p@gate@fetch@k".into(),
                name: "deps".into(),
                at: at.map(String::from),
                upper: upper.into(),
                work: "/r/jobs/j.1/cow/deps/work".into(),
            }]
        })
    };
    let a = on_runner(&cow("/r/jobs/j.1/cow/deps/upper", None), &rcaps()).unwrap();
    let want = "/r/jobs/j.1/cow/deps/work.mnt:/art/deps:rw";
    assert!(a.iter().any(|s| s == want), "{a:?}");
    assert!(
        !a.iter()
            .any(|s| s.starts_with("/r/artifacts/p@gate@fetch@k:")),
        "the artifact is never a bind of its own: {a:?}"
    );
    for bad in ["/r/a,b", "/r/a:b", "rel/upper"] {
        assert!(
            on_runner(&cow(bad, None), &rcaps()).is_err(),
            "upper {bad:?}"
        );
    }
}

/// [D] Where no overlay mounts, a `cow` use is a folder of the attempt's own, mounted writable at the same place: it needs
/// no mount of the runner's own.
#[test]
fn a_cow_use_with_no_overlay_mounts_the_attempts_own_copy() {
    let copy = |host: &str, at: Option<&str>| {
        with_runner(|m| {
            m.uses = vec![UseMount::Copy {
                host: host.into(),
                name: "deps".into(),
                at: at.map(String::from),
            }]
        })
    };
    let own = "/r/jobs/j.1/cow/deps/copy";
    for (at, inside) in [(None, "/art/deps"), (Some("vendor"), "/work/vendor")] {
        let r = copy(own, at);
        let a = on_runner(&r, &rcaps()).unwrap();
        let want = format!("{own}:{inside}:rw,Z");
        assert!(a.windows(2).any(|w| w == ["-v", want.as_str()]), "{a:?}");
        assert!(
            !own_mounts(&r)
                .iter()
                .any(|m| m.lowers == [PathBuf::from(own)])
        );
    }
    assert!(on_runner(&copy("rel/copy", None), &rcaps()).is_err());
    for bad in ["..", "/abs", "a:b", ""] {
        assert!(
            on_runner(&copy(own, Some(bad)), &rcaps()).is_err(),
            "{bad:?}"
        );
    }
}

/// [D] An `at` use is mounted at its path under the job's tree (`/work/AT`), read-only or `cow`; an `at` that leaves
/// the tree, or holds a character the mount option cannot, is refused.
#[test]
fn at_mounts_inside_the_tree() {
    let ro = |at: &str| {
        with_runner(|m| {
            m.uses = vec![UseMount::At {
                host: "/r/artifacts/p@gate@fetch@k".into(),
                name: "deps".into(),
                at: at.into(),
            }]
        })
    };
    let a = on_runner(&ro("vendor/crates"), &rcaps()).unwrap();
    assert!(
        a.iter()
            .any(|s| s == "/r/artifacts/p@gate@fetch@k:/work/vendor/crates:ro,z"),
        "{a:?}"
    );
    for bad in ["..", "a/../b", "/abs", "a:b", "a,b", "", "a//b"] {
        assert!(on_runner(&ro(bad), &rcaps()).is_err(), "{bad:?}");
    }
    let cow = with_runner(|m| {
        m.uses = vec![UseMount::Cow {
            host: "/r/artifacts/p@gate@fetch@k".into(),
            name: "deps".into(),
            at: Some("vendor".into()),
            upper: "/r/u".into(),
            work: "/r/w".into(),
        }]
    });
    let a = on_runner(&cow, &rcaps()).unwrap();
    assert!(a.iter().any(|s| s == "/r/w.mnt:/work/vendor:rw"), "{a:?}");
}

/// [D] (`tmp = "disk"`) A job's `/tmp` is a tmpfs unless its pack puts it on disk: then a host folder is mounted
/// there `rw,Z` and the tmpfs is gone, so a big fixture is no memory. The folder must be a plain absolute path.
#[test]
fn tmp_on_disk_mounts_a_host_folder_in_place_of_the_tmpfs() {
    let r = with_runner(|_| {});
    let a = on_runner(&r, &rcaps()).unwrap();
    let tmpfs = a.iter().position(|s| s == "--tmpfs").unwrap();
    assert_eq!(a[tmpfs + 1], "/tmp");
    assert!(!a.iter().any(|s| s.ends_with(":/tmp:rw,Z")), "{a:?}");
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    ra.tmp = Some("/r/jobs/x1a.1/tmp".into());
    let a = strs(argv(&r, &rcaps(), &ra).unwrap());
    assert!(!a.iter().any(|s| s == "--tmpfs"), "{a:?}");
    assert!(
        a.iter().any(|s| s == "/r/jobs/x1a.1/tmp:/tmp:rw,Z"),
        "{a:?}"
    );
    for bad in ["rel/tmp", "/r/a:b", "/r/a,b"] {
        ra.tmp = Some(bad.into());
        assert!(argv(&r, &rcaps(), &ra).is_err(), "{bad:?}");
    }
}

/// [D] (Task 32) A job's container dumps no core (`--ulimit core=1`: a piped `core_pattern` honours 1, not 0, so a
/// crashing child ends at once and does not read as a hang) and has an init as PID 1, which reaps what its job
/// orphans, before the image.
#[test]
fn a_job_container_has_no_core_dump_and_an_init() {
    let r = with_runner(|_| {});
    let a = on_runner(&r, &rcaps()).unwrap();
    let image = a.iter().position(|s| s == REF).expect("the image");
    let u = a.iter().position(|s| s == "--ulimit").expect("--ulimit");
    assert_eq!(a[u + 1], "core=1", "{a:?}");
    let i = a.iter().position(|s| s == "--init").expect("--init");
    assert!(u < image && i < image, "{a:?}");
}

/// [D] An image used `ro` is mounted from the image store read-only.
#[test]
fn an_image_ro_use_mounts_the_image_read_only() {
    let r = with_runner(|m| {
        m.uses = vec![UseMount::Image {
            id: IMG_ID.into(),
            name: "tc".into(),
        }]
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    let want = format!("type=image,source={IMG_ID},destination=/art/tc,rw=false");
    assert!(a.iter().any(|s| s == &want), "{a:?}");
    let r = with_runner(|m| {
        m.uses = vec![UseMount::Image {
            id: "not-an-id".into(),
            name: "tc".into(),
        }]
    });
    assert!(on_runner(&r, &rcaps()).is_err());
}

/// [D] A job runs an image by ID only when the image's label names the artifact's key.
#[test]
fn a_mismatched_label_is_refused() {
    let mut r = runner_req(&["ls"]);
    r.keys = None;
    for label in [None, Some("f".repeat(64))] {
        r.image = ImageRef::Id {
            id: IMG_ID.into(),
            key: key(),
            label,
        };
        let e = on_runner(&r, &rcaps()).unwrap_err();
        assert!(e.message.contains("label"), "{e:?}");
    }
    r.image = ImageRef::Id {
        id: IMG_ID.into(),
        key: key(),
        label: Some(KEY.into()),
    };
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(a.iter().any(|s| s == IMG_ID), "{a:?}");
}

/// [D] A networked build is refused unless the runner allows `build-net` for the project; `--pull=never` always.
#[test]
fn build_net_for_another_project_is_refused() {
    let b = |net| BuildReq {
        key: key(),
        containerfile: "/w/Containerfile".into(),
        context: "/w".into(),
        cache: "/r/jobs/x/dnf".into(),
        iidfile: "/r/jobs/x/image.id".into(),
        net,
        proxy: None,
        from: None,
    };
    let plain = RunnerArgs::runner("drgnx-run", "hub1", "s.slice");
    assert!(
        build_argv(&b(true), &plain).is_err(),
        "no opt-in for this project"
    );
    let a = strs(build_argv(&b(false), &plain).unwrap());
    assert!(
        a.contains(&"--pull=never".to_string()) && a.contains(&"--network=none".to_string()),
        "{a:?}"
    );
    assert!(
        a.iter().any(|s| s == &format!("org.drgnx.artifact={KEY}")),
        "{a:?}"
    );
    let mut allowed = plain;
    allowed.allowed = vec![Feature::BuildNet];
    let a = strs(build_argv(&b(true), &allowed).unwrap());
    assert!(!a.contains(&"--network=none".to_string()), "{a:?}");
}

/// [D] An image build sees the runner's package cache at the one path the recipe's scripts read.
#[test]
fn an_image_build_mounts_the_runners_package_cache_where_the_recipe_reads_it() {
    let b = BuildReq {
        key: key(),
        containerfile: "/w/Containerfile".into(),
        context: "/w".into(),
        cache: "/r/cache/p/private/gate/image-build".into(),
        iidfile: "/r/jobs/x/image.id".into(),
        net: false,
        proxy: None,
        from: None,
    };
    let a = strs(build_argv(&b, &RunnerArgs::runner("drgnx-run", "hub1", "s.slice")).unwrap());
    assert!(
        a.iter()
            .any(|s| s == "/r/cache/p/private/gate/image-build:/var/cache/drgnx-build:z"),
        "{a:?}"
    );
}

/// [D] (placement spec §11 M2): the base input made present here (pulled, or copied without its repository digest)
/// is the build's `--from`, by image ID; an ID that is not one is refused.
#[test]
fn a_base_input_is_the_builds_from() {
    let mut b = BuildReq {
        key: key(),
        containerfile: "/w/Containerfile".into(),
        context: "/w".into(),
        cache: "/r/c".into(),
        iidfile: "/r/jobs/x/image.id".into(),
        net: false,
        proxy: None,
        from: Some(IMG_ID.into()),
    };
    let ra = RunnerArgs::runner("drgnx-run", "hub1", "s.slice");
    let a = strs(build_argv(&b, &ra).unwrap());
    assert!(a.contains(&format!("--from={IMG_ID}")), "{a:?}");
    b.from = Some("--privileged".into());
    assert!(build_argv(&b, &ra).is_err());
}

/// [D] A pull is by digest only.
#[test]
fn a_pull_is_by_digest_only() {
    assert!(pull_argv("registry.example/x:latest").is_err());
    assert!(pull_argv(&format!("registry.example/x@sha256:{}", "a".repeat(64))).is_ok());
    assert!(pull_argv("-x@sha256:aa").is_err());
}

/// [D] `ptrace` maps to the one capability.
#[test]
fn ptrace_adds_only_the_ptrace_capability() {
    let mut r = runner_req(&["ls"]);
    r.keys = None;
    r.features = vec![Feature::Ptrace];
    // not allowed for the project here: refused
    assert!(on_runner(&r, &rcaps()).is_err());
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    ra.allowed = vec![Feature::Ptrace];
    let a = strs(argv(&r, &rcaps(), &ra).unwrap());
    assert!(a.iter().any(|s| s == "--cap-add=SYS_PTRACE"), "{a:?}");
    assert!(
        !a.iter()
            .any(|s| s.contains("privileged") || s.contains("seccomp=unconfined"))
    );
    assert_eq!(Feature::parse("ptrace"), Some(Feature::Ptrace));
    let r = ContainerReq {
        features: vec![],
        ..r
    };
    assert!(
        !on_runner(&r, &rcaps())
            .unwrap()
            .iter()
            .any(|s| s.contains("PTRACE"))
    );
}

/// [D] A stage that declares no outputs gets no build folder: no output mount, no variable for one.
#[test]
fn a_stage_without_outputs_mounts_no_build_folder() {
    let r = with_runner(|m| m.outputs.clear());
    let a = on_runner(&r, &rcaps()).unwrap();
    let mounts: Vec<&String> = a
        .windows(2)
        .filter(|w| w[0] == "-v")
        .map(|w| &w[1])
        .collect();
    assert!(
        !mounts
            .iter()
            .any(|m| m.contains(":/target") || m.contains(":/outputs")),
        "{mounts:?}"
    );
    assert!(!a.iter().any(|s| s.contains("TARGET_DIR")), "{a:?}");
}

/// [D] The builder names no tool: a `plain` stage's argv holds no tool variable (the preset's `env` is where a
/// tool's variable comes from, and only a stage that names the preset gets it), whatever outputs it mounts.
#[test]
fn no_tool_env_in_any_argv_without_a_preset() {
    let r = with_runner(|m| {
        m.outputs = vec![
            OutputMount {
                layer: None,
                host: "/r/o/one".into(),
                inside: "/outputs/one".into(),
            },
            OutputMount {
                layer: None,
                host: "/r/o/two".into(),
                inside: "/work/two".into(),
            },
        ]
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(!a.iter().any(|s| s.contains("CARGO_")), "{a:?}");
    let mounts: Vec<&String> = a
        .windows(2)
        .filter(|w| w[0] == "-v")
        .map(|w| &w[1])
        .collect();
    assert!(mounts.iter().any(|m| *m == "/r/o/one:/outputs/one:rw,Z"));
    assert!(mounts.iter().any(|m| *m == "/r/o/two:/work/two:rw,Z"));
    // an output may not shadow our sockets or climb out
    for inside in [
        "/run/drgnx",
        "/etc",
        "/a/../work",
        "outputs/x",
        "/outputs:x",
    ] {
        let r = with_runner(|m| {
            m.outputs = vec![OutputMount {
                layer: None,
                host: "/r/o/one".into(),
                inside: inside.into(),
            }]
        });
        assert!(on_runner(&r, &rcaps()).is_err(), "{inside}");
    }
}

/// [D] A job's variables are plain names of its own: the argv builder's and drgnx's are refused, and no `DRGNX_`
/// name is ever written by the builder itself.
#[test]
fn no_drgnx_env_name_in_the_argv_builder() {
    let r = with_runner(|m| m.env = vec![("RUSTFLAGS".into(), "-Dwarnings".into())]);
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(a.iter().any(|s| s == "RUSTFLAGS=-Dwarnings"), "{a:?}");
    for bad in ["DRGNX_X", "MAKEFLAGS", "A B", "1A", ""] {
        let r = with_runner(|m| m.env = vec![(bad.into(), "v".into())]);
        assert!(on_runner(&r, &rcaps()).is_err(), "{bad:?}");
    }
    let r = with_runner(|m| m.env = vec![("OK".into(), "a\nb".into())]);
    assert!(on_runner(&r, &rcaps()).is_err(), "a newline in a value");
    let src = include_str!("../../podman.rs");
    let body = src.split("#[cfg(test)]").next().unwrap();
    let writes_drgnx = body
        .lines()
        .any(|l| l.contains("\"-e\"") && l.contains("DRGNX_"));
    assert!(!writes_drgnx);
}

/// [D] pure: what the runner itself sets reaches the container, after the job's own variables, and it is the only way to a
/// `DRGNX_` name of its own.
#[test]
fn the_runners_own_variables_follow_the_jobs() {
    let r = with_runner(|m| m.env = vec![("RUSTFLAGS".into(), "-Dwarnings".into())]);
    let ra = RunnerArgs {
        own: vec![crate::ownvar::OwnVar::Island("0-5,12-17".into())],
        ..RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-timing-x1a.slice")
    };
    let a = argv(&r, &rcaps(), &ra).map(strs).unwrap();
    let at = |v: &str| a.windows(2).position(|w| w[0] == "-e" && w[1] == v);
    let island = at("DRGNX_PERF_ISLAND=0-5,12-17");
    assert!(
        island.is_some() && at("RUSTFLAGS=-Dwarnings") < island,
        "{a:?}"
    );
}

/// [D] The gate's partition of a cache is mounted read-only beside the author's own.
#[test]
fn the_gate_cache_is_read_only() {
    let r = with_runner(|m| {
        m.caches = vec![CacheMount {
            host: "/r/cache/p/public/author/cargo".into(),
            inside: "/cache/cargo".into(),
            gate_ro: Some(("/r/cache/p/public/gate/cargo".into(), "cargo".into())),
        }]
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    assert!(
        a.iter()
            .any(|s| s == "/r/cache/p/public/gate/cargo:/cache-gate/cargo:ro,z"),
        "{a:?}"
    );
    assert!(ART_INSIDE.starts_with('/') && GATE_CACHE_INSIDE.starts_with('/'));
}

/// [D] The folder of a cache's stats output ([`STATS_INSIDE`], which the runner itself mounts after a stage's own
/// outputs) is an output path the argv builder takes: the switch proof run of 2026-12-11 had every stage with a
/// `stats` command end `infra: setup` on it.
#[test]
fn the_stats_folder_is_an_output_the_runner_takes() {
    let r = with_runner(|m| {
        m.outputs.push(OutputMount {
            layer: None,
            host: "/r/attempt/cache-stats".into(),
            inside: STATS_INSIDE.into(),
        })
    });
    let a = on_runner(&r, &rcaps()).unwrap_or_else(|e| panic!("{}", e.message));
    assert!(
        a.iter()
            .any(|s| s == "/r/attempt/cache-stats:/drgnx-stats:rw,Z"),
        "{a:?}"
    );
}

/// [D] An attempt that can't start because of what its job's spec asked for (an output, a cache or a variable of
/// its pack the builder refuses) ends `infra: pack`, which no strike counts; one the runner's own state caused (no
/// render node here) ends `infra: setup`, the runner's strike.
#[test]
fn a_refusal_the_job_caused_is_infra_pack_and_the_runners_is_infra_setup() {
    use forseti::classify::{cant_start, infra};
    let job_caused = [
        with_runner(|m| {
            m.outputs = vec![OutputMount {
                layer: None,
                host: "/r/o/one".into(),
                inside: "/etc".into(),
            }]
        }),
        with_runner(|m| {
            m.caches = vec![CacheMount {
                host: "/r/c".into(),
                inside: "/tmp".into(),
                gate_ro: None,
            }]
        }),
        with_runner(|m| m.env = vec![("DRGNX_X".into(), "v".into())]),
        runner_req(&[]),
    ];
    for r in job_caused {
        let e = on_runner(&r, &rcaps()).expect_err("refused").into_error();
        assert_eq!(cant_start(&e), infra::PACK, "{e}");
    }
    let mut no_node = runner_req(&["true"]);
    no_node.features = vec![Feature::Render];
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    ra.allowed = vec![Feature::Render];
    ra.render_node = None;
    let e = argv(&no_node, &rcaps(), &ra)
        .expect_err("no render node")
        .into_error();
    assert_eq!(cant_start(&e), infra::SETUP, "{e}");
}

/// [D] pure (the nested-containers design, 3.3): a job with `nested-containers` is id 0 of podman's default rootless map
/// in place of `--userns=keep-id`, gets the owned capability set and the sandbox arguments, and keeps every other fixed
/// flag (`--cap-drop=all` first, `no-new-privileges`, no network, the default seccomp profile); not allowed, it is refused
#[test]
fn a_nested_containers_job_is_root_of_its_own_namespace_with_the_owned_set() {
    let plain = on_runner(&req(&["ls"]), &caps()).unwrap();
    let mut r = req(&["ls"]);
    r.features = vec![Feature::NestedContainers];
    let e = on_runner(&r, &caps()).unwrap_err();
    assert!(e.message.contains("nested-containers"), "{e:?}");
    let mut ra = RunnerArgs::runner("drgnx-run", "hub1", "drgnx-runner-work-x1a.slice");
    // (its folder for the read-only views: the refusal is the grant's)
    ra.views = Some("/r/jobs/x1a.1/ro".into());
    let e = argv(&r, &caps(), &ra).unwrap_err();
    assert!(e.message.contains("nested-containers"), "{e:?}");
    ra.allowed = vec![Feature::NestedContainers];
    let a = strs(argv(&r, &caps(), &ra).unwrap());
    // the head is the plain job's with the one swap
    let at = plain.iter().position(|s| s == "--userns=keep-id").unwrap();
    assert_eq!(a[at], nested::NESTED_USER, "{a:?}");
    assert_eq!(a[..at], plain[..at]);
    assert_eq!(a[at + 1..at + 4], plain[at + 1..at + 4], "{a:?}");
    assert!(!a.iter().any(|s| s.starts_with("--userns")), "{a:?}");
    for arg in nested::NESTED_ARGS.iter().chain(SANDBOX_ARGS.iter()) {
        assert_eq!(a.iter().filter(|s| s == arg).count(), 1, "{arg}: {a:?}");
    }
    // the job's own podman unpacks an image's layers in a child that chroots into the layer folder ("chroot ".": operation
    // not permitted" without SYS_CHROOT), and its crun drops capabilities from a container's bounding set ("prctl drop
    // bounding: Operation not permitted" without SETPCAP); the whole list, so one more needs the user's word and this line
    let caps: Vec<&str> = a
        .iter()
        .filter_map(|s| s.strip_prefix("--cap-add="))
        .flat_map(|caps| caps.split(','))
        .collect();
    assert_eq!(
        caps,
        [
            "CHOWN",
            "DAC_OVERRIDE",
            "FOWNER",
            "SETUID",
            "SETGID",
            "SETFCAP",
            "SETPCAP",
            "SYS_ADMIN",
            "NET_ADMIN",
            "KILL",
            "SYS_CHROOT"
        ],
        "{a:?}"
    );
    for arg in [
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--network=none",
        "--read-only",
    ] {
        assert!(a.iter().any(|s| s == arg), "{arg}: {a:?}");
    }
    assert!(
        !a.iter().any(|s| s.contains("privileged")
            || s.contains("seccomp")
            || s.starts_with("--device")
            || s.contains("keep-id")),
        "{a:?}"
    );
    assert_eq!(
        Feature::parse("nested-containers"),
        Some(Feature::NestedContainers)
    );
    assert_eq!(Feature::NestedContainers.name(), "nested-containers");
    // the other features' jobs keep keep-id
    for f in [Feature::Sandbox, Feature::Kvm, Feature::Ptrace] {
        let a = with_feature(f, &[f]).unwrap();
        assert!(a.iter().any(|s| s == "--userns=keep-id"), "{f:?}: {a:?}");
        assert!(!a.iter().any(|s| s == nested::NESTED_USER), "{f:?}: {a:?}");
        for cap in ["SYS_CHROOT", "SETPCAP"] {
            assert!(!a.iter().any(|s| s.contains(cap)), "{f:?}: {a:?}");
        }
    }
}
